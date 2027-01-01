//! Hybrid local search over files, archives, Git trees and SQLite databases.
//!
//! The index stores overlapping chunks with location metadata plus optional
//! embeddings. Queries can use BM25 (FTS5), semantic similarity (embeddings) or
//! a reciprocal-rank fusion (RRF) of both.

mod adapters;
mod db;
mod fuse;

use crate::ai::AiOptions;
use crate::util::{extension_of, parse_extensions, which};
use adapters::*;
use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, Subcommand, ValueEnum};
use db::*;
use fuse::{fts_query, fuse_rrf, RRF_K};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use tbx_ai_core::{AiClient, ChatRequest, Provider};
use tbx_core::{json_error, json_ok, progress_bar, Context as TbxContext, Tool};
use walkdir::WalkDir;

const DEFAULT_CHUNK_SIZE: usize = 1000;
const DEFAULT_OVERLAP: usize = 200;
const EMBED_BATCH: usize = 64;
const DEFAULT_MAX_ARCHIVE_BYTES: u64 = 50 * 1024 * 1024;
const DEFAULT_SQLITE_ROWS: usize = 10_000;
const DEFAULT_SQLITE_TIMEOUT: u64 = 10;

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMode {
    /// BM25 keyword results fused with semantic results using RRF
    #[default]
    Hybrid,
    /// Embedding cosine similarity only
    Semantic,
    /// FTS5 BM25 only; no AI provider is used
    Keyword,
}

#[derive(Subcommand, Debug)]
pub enum SearchCmd {
    /// Index files, archives, Git repositories and SQLite databases
    #[command(
        long_about = "Index files, archives, Git repositories and SQLite databases into a SQLite database.\n\n\
        Examples:\n  \
        tbx search index -r notes/                           # index a directory\n  \
        tbx search index --ext md,txt notes/                # filter extensions\n  \
        tbx search index --db my.db --chunk-size 800 notes/ # custom database\n  \
        tbx search index repo/                              # index tracked files at HEAD\n  \
        tbx search index --git-revision v1.2 repo/          # index another revision\n  \
        tbx search index --no-embeddings -r notes/          # keyword-only, no AI calls\n  \
        tbx --dry-run search index -r notes/                # preview\n\n\
        Plain text is split into overlapping chunks. PDF, DOCX, XLSX, PPTX, HTML, EPUB, EML \
        and IPYNB files are extracted with `tbx extract`'s native engine (and optional \
        external engines when installed). ZIP/TAR/TAR.GZ archives are traversed and \
        TAR.ZST archives require the `zstd` executable. Git repositories are indexed at \
        the committed tree (tracked files) and SQLite databases table-by-table.\n\n\
        Unchanged inputs are skipped using a blake3 content hash plus adapter version. \
        The embedding model and chunking settings are recorded in the database and must \
        match on subsequent index/query runs. Use --no-embeddings for an index that only \
        needs keyword search. --json emits one JSON object per file/entry: \
        {\"path\",\"chunks\",\"status\"} or {\"path\",\"status\":\"error\",\"error\"}."
    )]
    Index(SearchIndexArgs),
    /// Search indexed content with BM25, embeddings or hybrid RRF
    #[command(
        long_about = "Search indexed content by keyword, semantic similarity or both.\n\n\
        Examples:\n  \
        tbx search query 'how does authentication work'       # hybrid, top 5\n  \
        tbx search query --mode keyword 'database config'     # no AI provider needed\n  \
        tbx search query --top-k 10 --json 'database config'  # JSONL results\n  \
        tbx search query --type pdf --path 'docs/*' 'query'   # filters\n  \
        tbx search query --since 2024-01-01 'query'           # recent documents\n  \
        tbx search query --answer 'where is the API key set?' # AI answer\n  \
        tbx search query --db my.db --provider openai 'query'\n\n\
        --mode hybrid (default) fuses FTS5 BM25 and embedding similarity with \
        reciprocal-rank fusion (k=60). If the index contains no embeddings, hybrid \
        falls back to BM25 with a warning. --mode keyword never creates an AI client. \
        --mode semantic requires embeddings. In hybrid mode a failed embedding call \
        (provider down, model unavailable, dimension mismatch) is returned as an error; \
        use --mode keyword for keyword-only operation. --answer uses the chat model. \
        --min-score applies to cosine similarity only and does not filter BM25 results.\n\
        Filters: --type (text/code/pdf/docx/html/git/sqlite/archive or an extension), \
        --ext, --path (substring or * / ? glob on path/location; * may cross directory \
        separators), --since (YYYY-MM-DD or \
        RFC 3339; document metadata date if present else file/commit time), \
        --git-revision and --commit (hash prefix).\n\
        --json emits one object per hit with path, chunk, score, text, kind/source/\
        extension, semantic_score, keyword_score and a location object \
        {label,page,line_start,line_end,offset,commit,revision,table,column,row_id,kind,entry};\n\
        --answer adds {\"answer\",\"citations\"} as a final line."
    )]
    Query(SearchQueryArgs),
}

#[derive(Args, Debug)]
pub struct SearchIndexArgs {
    /// Files or directories to index
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,

    /// SQLite database path
    #[arg(long, default_value = ".tbx-search.db")]
    pub db: PathBuf,

    /// Recurse into directories
    #[arg(short, long)]
    pub recursive: bool,

    /// Comma-separated extension filter (default: text, code, documents, SQLite and archives)
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    pub ext: Option<Vec<String>>,

    /// Maximum characters per chunk
    #[arg(long, default_value_t = DEFAULT_CHUNK_SIZE)]
    pub chunk_size: usize,

    /// Characters of overlap between chunks
    #[arg(long, default_value_t = DEFAULT_OVERLAP)]
    pub overlap: usize,

    /// Embedding model override
    #[arg(long, value_name = "MODEL")]
    pub embed_model: Option<String>,

    /// Git revision to index for Git repositories
    #[arg(long, value_name = "REV", default_value = "HEAD")]
    pub git_revision: String,

    /// Build a keyword-only index without embeddings (no AI provider needed)
    #[arg(long)]
    pub no_embeddings: bool,

    /// Maximum uncompressed bytes read from one archive entry and in total
    #[arg(long, value_name = "BYTES", default_value_t = DEFAULT_MAX_ARCHIVE_BYTES)]
    pub max_archive_bytes: u64,

    /// Maximum rows read per SQLite table
    #[arg(long, value_name = "ROWS", default_value_t = DEFAULT_SQLITE_ROWS)]
    pub sqlite_rows: usize,

    /// SQLite scan timeout in seconds
    #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_SQLITE_TIMEOUT)]
    pub sqlite_timeout: u64,

    #[command(flatten)]
    pub ai: AiOptions,
}

#[derive(Args, Debug)]
pub struct SearchQueryArgs {
    /// Natural-language query
    pub query: String,

    /// SQLite database path
    #[arg(long, default_value = ".tbx-search.db")]
    pub db: PathBuf,

    /// Number of results to return
    #[arg(short = 'k', long, default_value_t = 5)]
    pub top_k: usize,

    /// Minimum cosine similarity (semantic results / hybrid semantic component)
    #[arg(long, default_value_t = 0.0)]
    pub min_score: f32,

    /// Ranking mode
    #[arg(long, value_enum, default_value = "hybrid")]
    pub mode: SearchMode,

    /// Comma-separated type filter: text/code/pdf/docx/html/git/sqlite/archive or an extension
    #[arg(long = "type", value_name = "LIST", value_delimiter = ',')]
    pub types: Option<Vec<String>>,

    /// Comma-separated extension filter
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    pub ext: Option<Vec<String>>,

    /// Path substring or glob (* and ?)
    #[arg(long, value_name = "PATTERN")]
    pub path: Option<String>,

    /// Only documents newer than this date/commit time (YYYY-MM-DD or RFC 3339)
    #[arg(long, value_name = "DATE")]
    pub since: Option<String>,

    /// Only documents indexed from this Git revision
    #[arg(long, value_name = "REV")]
    pub git_revision: Option<String>,

    /// Only documents from this commit (hash prefix)
    #[arg(long, value_name = "HASH")]
    pub commit: Option<String>,

    /// Ask the chat model to answer from the retrieved chunks
    #[arg(long)]
    pub answer: bool,

    /// Embedding model override (must match the index)
    #[arg(long, value_name = "MODEL")]
    pub embed_model: Option<String>,

    #[command(flatten)]
    pub ai: AiOptions,
}

pub struct SearchTool {
    pub cmd: SearchCmd,
}

impl Tool for SearchTool {
    fn name(&self) -> &'static str {
        "search"
    }

    fn description(&self) -> &'static str {
        "Hybrid BM25 + embedding local search over files, archives, Git and SQLite"
    }

    fn run(&self, ctx: &TbxContext) -> Result<()> {
        match &self.cmd {
            SearchCmd::Index(args) => run_index(args, ctx),
            SearchCmd::Query(args) => run_query(args, ctx).map(|_| ()),
        }
    }
}

#[derive(Debug, Default)]
struct IndexReport {
    indexed: usize,
    unchanged: usize,
    errors: usize,
    skipped: usize,
    chunks: usize,
    warnings: usize,
}

#[derive(Debug, Clone)]
struct SearchHit {
    path: String,
    chunk: i64,
    score: f32,
    text: String,
    location: String,
    kind: String,
    source: String,
    extension: String,
    page: Option<i64>,
    line_start: Option<i64>,
    line_end: Option<i64>,
    offset: Option<i64>,
    entry: Option<String>,
    table: Option<String>,
    column: Option<String>,
    row_id: Option<i64>,
    commit: Option<String>,
    revision: Option<String>,
    semantic_score: Option<f32>,
    keyword_score: Option<f32>,
    doc_date: Option<i64>,
    modified: i64,
}

#[derive(Debug)]
struct IndexedFile {
    status: &'static str,
    chunks: usize,
}

#[derive(Debug)]
struct StoredChunk {
    path: String,
    chunk_index: i64,
    text: String,
    embedding: Vec<u8>,
    dim: i64,
    kind: String,
    source: String,
    extension: String,
    page: Option<i64>,
    line_start: Option<i64>,
    line_end: Option<i64>,
    offset: Option<i64>,
    entry: Option<String>,
    table_name: Option<String>,
    column_name: Option<String>,
    row_id: Option<i64>,
    commit_hash: Option<String>,
    revision: Option<String>,
    location: Option<String>,
    modified: i64,
    doc_date: Option<i64>,
    bm25: Option<f64>,
}

#[derive(Debug, Clone)]
enum IndexSource {
    File(PathBuf),
    GitRepo(PathBuf),
}

impl IndexSource {
    fn label(&self) -> String {
        match self {
            Self::File(path) | Self::GitRepo(path) => path.to_string_lossy().to_string(),
        }
    }
}

fn hash_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

// ---------------------------------------------------------------------------
// Index orchestration
// ---------------------------------------------------------------------------

fn run_index(args: &SearchIndexArgs, ctx: &TbxContext) -> Result<()> {
    let client = if args.no_embeddings {
        None
    } else {
        Some(args.ai.client()?)
    };
    run_index_inner(args, ctx, client.as_ref())
}

#[cfg(test)]
fn run_index_with_client(
    args: &SearchIndexArgs,
    ctx: &TbxContext,
    client: &AiClient,
) -> Result<()> {
    // A keyword-only index must not talk to a provider even when a test (or an
    // embedding-capable caller) supplies a client.
    let client = if args.no_embeddings {
        None
    } else {
        Some(client)
    };
    run_index_inner(args, ctx, client)
}

fn run_index_inner(
    args: &SearchIndexArgs,
    ctx: &TbxContext,
    client: Option<&AiClient>,
) -> Result<()> {
    if args.chunk_size == 0 {
        bail!("--chunk-size must be greater than 0");
    }
    if args.overlap >= args.chunk_size {
        bail!("--overlap must be smaller than --chunk-size");
    }
    if args.sqlite_rows == 0 {
        bail!("--sqlite-rows must be greater than 0");
    }
    if args.sqlite_timeout == 0 {
        bail!("--sqlite-timeout must be greater than 0");
    }

    let ext_filter = args.ext.as_deref().map(parse_extensions);
    let sources = collect_sources(&args.paths, args.recursive, ext_filter.as_deref(), &args.db)?;

    let provider: Provider = args.ai.provider.into();
    let embed_model = args
        .embed_model
        .clone()
        .unwrap_or_else(|| provider.default_embedding_model().to_string());

    if sources.is_empty() {
        emit_empty(ctx);
        return Ok(());
    }

    if ctx.dry_run {
        return preview_index(args, ctx, &sources, &embed_model);
    }

    if let Some(parent) = args.db.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create database directory {}", parent.display()))?;
        }
    }

    let conn = open_db(&args.db)?;
    ensure_meta(
        &conn,
        &args.ai.provider.to_string(),
        &embed_model,
        args.chunk_size,
        args.overlap,
    )?;
    ensure_index_mode(&conn, args)?;

    let mut indexer = Indexer::new(args, ctx, &conn, client, &embed_model, ext_filter);
    let progress = if sources.len() > 1 && !ctx.quiet {
        Some(progress_bar(sources.len() as u64))
    } else {
        None
    };

    for source in &sources {
        let label = source.label();
        if let Some(progress) = &progress {
            progress.set_message(label.clone());
        }
        if let Err(error) = indexer.process_source(source) {
            indexer.report.errors += 1;
            emit_error(ctx, &label, &error.to_string());
            if !ctx.continue_on_error {
                if let Some(progress) = &progress {
                    progress.finish_and_clear();
                }
                bail!("failed to index {label}: {error}");
            }
        }
        if let Some(progress) = &progress {
            progress.inc(1);
        }
    }
    if let Some(progress) = &progress {
        progress.finish_and_clear();
    }

    if !ctx.json {
        let report = &indexer.report;
        let mut summary = format!(
            "Indexed {} file(s), {} unchanged, {} error(s), {} chunk(s) into {}",
            report.indexed,
            report.unchanged,
            report.errors,
            report.chunks,
            args.db.display()
        );
        if report.skipped > 0 {
            summary.push_str(&format!(", {} skipped", report.skipped));
        }
        if report.warnings > 0 {
            summary.push_str(&format!(", {} warning(s)", report.warnings));
        }
        ctx.say(&summary);
    }
    Ok(())
}

fn ensure_index_mode(conn: &Connection, args: &SearchIndexArgs) -> Result<()> {
    if args.no_embeddings {
        if has_embeddings(conn)? {
            bail!(
                "index already contains embeddings; omit --no-embeddings or use a new --db for a keyword-only index"
            );
        }
        if meta_get(conn, "embed_dim")?.as_deref() != Some("0") {
            meta_set(conn, "embed_dim", "0")?;
        }
        return Ok(());
    }
    // Embeddings enabled: an index that contains chunks without vectors cannot
    // be upgraded in place because unchanged documents would be skipped and
    // would keep their empty vectors. Require a rebuild in that case.
    if count_chunks_without_embeddings(conn)? > 0 {
        bail!(
            "index contains chunks without embeddings; rebuild it into a new --db (or keep using --no-embeddings)"
        );
    }
    Ok(())
}

fn ensure_meta(
    conn: &Connection,
    provider: &str,
    model: &str,
    chunk_size: usize,
    overlap: usize,
) -> Result<()> {
    let expected = [
        ("provider", provider.to_string()),
        ("embed_model", model.to_string()),
        ("chunk_size", chunk_size.to_string()),
        ("overlap", overlap.to_string()),
    ];
    let has_documents: i64 =
        conn.query_row("SELECT COUNT(*) FROM documents", [], |row| row.get(0))?;
    if has_documents > 0 && meta_get(conn, "provider")?.is_none() {
        bail!("database is not a tbx search index");
    }
    for (key, value) in expected {
        if let Some(existing) = meta_get(conn, key)? {
            if existing != value {
                bail!(
                    "index setting '{}' is '{}', but requested '{}'; use the same settings or a new --db",
                    key,
                    existing,
                    value
                );
            }
        } else {
            meta_set(conn, key, &value)?;
        }
    }
    if meta_get(conn, "index_version")?.as_deref() != Some(ADAPTER_VERSION) {
        meta_set(conn, "index_version", ADAPTER_VERSION)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Source discovery
// ---------------------------------------------------------------------------

fn collect_sources(
    paths: &[PathBuf],
    recursive: bool,
    ext_filter: Option<&[String]>,
    db: &Path,
) -> Result<Vec<IndexSource>> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut repos: BTreeSet<PathBuf> = BTreeSet::new();

    for path in paths {
        if !path.exists() {
            bail!("path not found: {}", path.display());
        }
        if path.is_file() {
            if same_file_path(path, db) {
                continue;
            }
            if file_selected(path, ext_filter) {
                files.push(path.clone());
            }
        } else if path.is_dir() {
            if let Some(root) = git_repo_root(path) {
                repos.insert(root);
                continue;
            }
            if !recursive {
                bail!(
                    "{} is a directory; pass --recursive to index its files",
                    path.display()
                );
            }
            for entry in WalkDir::new(path)
                .min_depth(1)
                .into_iter()
                .filter_entry(|entry| {
                    entry.depth() == 0 || entry.file_name() != std::ffi::OsStr::new(".git")
                })
            {
                let entry = entry.with_context(|| format!("walk {}", path.display()))?;
                if !entry.file_type().is_file() {
                    continue;
                }
                if same_file_path(entry.path(), db) {
                    continue;
                }
                if file_selected(entry.path(), ext_filter) {
                    files.push(entry.path().to_path_buf());
                }
            }
        } else {
            bail!("not a regular file or directory: {}", path.display());
        }
    }

    files.sort();
    files.dedup();
    let mut sources: Vec<IndexSource> = files.into_iter().map(IndexSource::File).collect();
    sources.extend(repos.into_iter().map(IndexSource::GitRepo));
    Ok(sources)
}

fn git_repo_root(path: &Path) -> Option<PathBuf> {
    if !path.is_dir() {
        return None;
    }
    if path.file_name() == Some(std::ffi::OsStr::new(".git")) && path.join("HEAD").is_file() {
        let root = path
            .parent()
            .map(|parent| {
                if parent.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    parent.to_path_buf()
                }
            })
            .unwrap_or_else(|| PathBuf::from("."));
        return Some(root);
    }
    if path.join(".git").exists() {
        return Some(path.to_path_buf());
    }
    None
}

fn file_selected(path: &Path, ext_filter: Option<&[String]>) -> bool {
    // Archives are containers: they are always traversed so their entries can
    // be filtered by the requested extensions. Non-archive files must match
    // the explicit filter, or the default set of indexable extensions.
    if archive_format(path).is_some() {
        return true;
    }
    let ext = extension_of(path).unwrap_or_default();
    match ext_filter {
        Some(filter) => filter.iter().any(|candidate| candidate == &ext),
        None => is_indexable_extension(&ext) || is_sqlite_extension(&ext) || peek_sqlite(path),
    }
}

fn sqlite_source(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let ext = extension_of(path).unwrap_or_default();
    is_sqlite_extension(&ext) || peek_sqlite(path)
}

fn peek_sqlite(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    let read = file.read(&mut header).unwrap_or(0);
    is_sqlite_header(&header[..read])
}

fn same_file_path(candidate: &Path, db: &Path) -> bool {
    match (fs::canonicalize(candidate), fs::canonicalize(db)) {
        (Ok(candidate), Ok(db)) => candidate == db,
        _ => candidate == db,
    }
}

// ---------------------------------------------------------------------------
// Preview (dry run)
// ---------------------------------------------------------------------------

fn preview_index(
    args: &SearchIndexArgs,
    ctx: &TbxContext,
    sources: &[IndexSource],
    embed_model: &str,
) -> Result<()> {
    let ext_filter = args.ext.as_deref().map(parse_extensions);
    let mut total_docs = 0usize;
    let mut total_chunks = 0usize;

    for source in sources {
        match preview_source(args, ctx, source, ext_filter.as_deref(), &mut total_chunks) {
            Ok(documents) => total_docs += documents,
            Err(error) => {
                let label = source.label();
                emit_error(ctx, &label, &error.to_string());
                if !ctx.continue_on_error {
                    bail!("failed to preview {label}: {error}");
                }
            }
        }
    }

    if !ctx.json {
        ctx.say(&format!(
            "Preview: would index {} file(s) ({} chunk(s)) using {} for {}; no files were written.",
            total_docs,
            total_chunks,
            embed_model,
            args.db.display()
        ));
    }
    Ok(())
}

fn preview_source(
    args: &SearchIndexArgs,
    ctx: &TbxContext,
    source: &IndexSource,
    ext_filter: Option<&[String]>,
    total_chunks: &mut usize,
) -> Result<usize> {
    match source {
        IndexSource::File(path) => {
            if let Some(format) = archive_format(path) {
                return preview_archive(args, ctx, path, format, ext_filter, total_chunks);
            }
            if sqlite_source(path) {
                let label = path.to_string_lossy().to_string();
                let extract = extract_sqlite(
                    path,
                    args.chunk_size,
                    args.overlap,
                    args.sqlite_rows,
                    args.sqlite_timeout,
                )?;
                for warning in &extract.warnings {
                    emit_warning(ctx, Some(&label), warning);
                }
                *total_chunks += extract.chunks.len();
                emit_index_line(ctx, &label, "planned", extract.chunks.len());
                return Ok(1);
            }
            let label = path.to_string_lossy().to_string();
            let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
            let extension = extension_of(path).unwrap_or_default();
            let content =
                extract_content(&bytes, &extension, &label, args.chunk_size, args.overlap)?;
            for warning in &content.warnings {
                emit_warning(ctx, Some(&label), warning);
            }
            *total_chunks += content.chunks.len();
            emit_index_line(ctx, &label, "planned", content.chunks.len());
            Ok(1)
        }
        IndexSource::GitRepo(root) => preview_git(args, ctx, root, ext_filter, total_chunks),
    }
}

fn preview_archive(
    args: &SearchIndexArgs,
    ctx: &TbxContext,
    path: &Path,
    format: ArchiveFormat,
    ext_filter: Option<&[String]>,
    total_chunks: &mut usize,
) -> Result<usize> {
    let label = path.to_string_lossy().to_string();
    if format == ArchiveFormat::TarZst && which("zstd").is_none() {
        emit_warning(
            ctx,
            Some(&label),
            "zstd executable not found; skipped .tar.zst archive",
        );
        return Ok(0);
    }
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let read = read_archive_entries(path, &bytes, format, args.max_archive_bytes, ext_filter)?;
    for warning in &read.warnings {
        emit_warning(ctx, Some(&label), warning);
    }
    let mut documents = 0usize;
    for entry in read.selected {
        let entry_path = format!("{label}!{}", entry.name);
        let extension = extension_of_label(&entry.name);
        if !is_rich_document_extension(&extension)
            && (is_binary_content(&entry.bytes) || std::str::from_utf8(&entry.bytes).is_err())
        {
            emit_warning(
                ctx,
                Some(&entry_path),
                "skipped binary or non-UTF-8 archive entry",
            );
            continue;
        }
        match extract_content(
            &entry.bytes,
            &extension,
            &entry_path,
            args.chunk_size,
            args.overlap,
        ) {
            Ok(content) => {
                for warning in &content.warnings {
                    emit_warning(ctx, Some(&entry_path), warning);
                }
                *total_chunks += content.chunks.len();
                emit_index_line(ctx, &entry_path, "planned", content.chunks.len());
                documents += 1;
            }
            Err(error) => emit_warning(ctx, Some(&entry_path), &format!("archive entry: {error}")),
        }
    }
    Ok(documents)
}

fn preview_git(
    args: &SearchIndexArgs,
    ctx: &TbxContext,
    root: &Path,
    ext_filter: Option<&[String]>,
    total_chunks: &mut usize,
) -> Result<usize> {
    let revision = args.git_revision.trim();
    let commit = git_resolve_revision(root, revision)?;
    let listing = git_list_files(root, revision, &commit)?;
    if listing.invalid_names > 0 {
        emit_warning(
            ctx,
            Some(&root.to_string_lossy()),
            &format!(
                "skipped {} tracked file(s) with non-UTF-8 paths",
                listing.invalid_names
            ),
        );
    }
    let mut documents = 0usize;
    for relative in &listing.files {
        let label = git_document_path(root, relative);
        if same_file_path(Path::new(&label), &args.db) {
            continue;
        }
        let extension = extension_of_label(relative);
        if !is_indexable_extension(&extension) {
            continue;
        }
        if let Some(filter) = ext_filter {
            if !filter.iter().any(|candidate| candidate == &extension) {
                continue;
            }
        }
        let bytes = match git_show(root, &commit, relative) {
            Ok(bytes) => bytes,
            Err(error) => {
                emit_warning(ctx, Some(&label), &error.to_string());
                continue;
            }
        };
        if bytes.len() as u64 > MAX_GIT_FILE_BYTES {
            emit_warning(
                ctx,
                Some(&label),
                &format!("skipped git file larger than {} bytes", MAX_GIT_FILE_BYTES),
            );
            continue;
        }
        if !is_rich_document_extension(&extension)
            && (is_binary_content(&bytes) || std::str::from_utf8(&bytes).is_err())
        {
            emit_warning(
                ctx,
                Some(&label),
                "skipped binary or non-UTF-8 tracked file",
            );
            continue;
        }
        match extract_content(&bytes, &extension, &label, args.chunk_size, args.overlap) {
            Ok(content) => {
                for warning in &content.warnings {
                    emit_warning(ctx, Some(&label), warning);
                }
                *total_chunks += content.chunks.len();
                emit_index_line(ctx, &label, "planned", content.chunks.len());
                documents += 1;
            }
            Err(error) => emit_warning(ctx, Some(&label), &error.to_string()),
        }
    }
    Ok(documents)
}

// ---------------------------------------------------------------------------
// Indexer
// ---------------------------------------------------------------------------

struct Indexer<'a> {
    args: &'a SearchIndexArgs,
    ctx: &'a TbxContext,
    conn: &'a Connection,
    client: Option<&'a AiClient>,
    embed_model: &'a str,
    ext_filter: Option<Vec<String>>,
    report: IndexReport,
}

impl<'a> Indexer<'a> {
    fn new(
        args: &'a SearchIndexArgs,
        ctx: &'a TbxContext,
        conn: &'a Connection,
        client: Option<&'a AiClient>,
        embed_model: &'a str,
        ext_filter: Option<Vec<String>>,
    ) -> Self {
        Self {
            args,
            ctx,
            conn,
            client,
            embed_model,
            ext_filter,
            report: IndexReport::default(),
        }
    }

    fn warn(&mut self, label: &str, message: &str) {
        self.report.warnings += 1;
        emit_warning(self.ctx, Some(label), message);
    }

    fn record(&mut self, label: &str, outcome: IndexedFile) {
        match outcome.status {
            "indexed" => {
                self.report.indexed += 1;
                self.report.chunks += outcome.chunks;
            }
            "unchanged" => self.report.unchanged += 1,
            "skipped" => self.report.skipped += 1,
            _ => {}
        }
        emit_index_line(self.ctx, label, outcome.status, outcome.chunks);
    }

    fn process_source(&mut self, source: &IndexSource) -> Result<()> {
        match source {
            IndexSource::File(path) => {
                if let Some(format) = archive_format(path) {
                    self.index_archive(path, format)
                } else if sqlite_source(path) {
                    self.index_sqlite(path)
                } else {
                    self.index_regular(path)
                }
            }
            IndexSource::GitRepo(root) => self.index_git_repo(root),
        }
    }

    fn index_regular(&mut self, path: &Path) -> Result<()> {
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        let label = path.to_string_lossy().to_string();
        let extension = extension_of(path).unwrap_or_default();
        let rich = is_rich_document_extension(&extension);
        let kind = content_kind_for_extension(&extension).to_string();
        let document = DocumentRecord {
            path: label.clone(),
            hash: hash_bytes(&bytes),
            size: bytes.len() as i64,
            modified: file_mtime(path),
            indexed_at: unix_now(),
            kind,
            source: if rich { "document" } else { "text" }.to_string(),
            extension,
            adapter_version: ADAPTER_VERSION.to_string(),
            commit_hash: None,
            revision: None,
            doc_date: None,
            title: None,
        };
        match self.prepare_content_document(document, &bytes, &label)? {
            None => self.record(
                &label,
                IndexedFile {
                    status: "unchanged",
                    chunks: 0,
                },
            ),
            Some((document, seeds)) => {
                let chunks = self.store_seeds(&document, seeds, None)?;
                let status = if chunks == 0 { "skipped" } else { "indexed" };
                self.record(&label, IndexedFile { status, chunks });
            }
        }
        Ok(())
    }

    fn index_sqlite(&mut self, path: &Path) -> Result<()> {
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        let label = path.to_string_lossy().to_string();
        let extension = extension_of(path).unwrap_or_default();
        let document = DocumentRecord {
            path: label.clone(),
            hash: hash_bytes(&bytes),
            size: bytes.len() as i64,
            modified: file_mtime(path),
            indexed_at: unix_now(),
            kind: "sqlite".to_string(),
            source: "sqlite".to_string(),
            extension,
            adapter_version: format!(
                "{ADAPTER_VERSION};rows={};timeout={}",
                self.args.sqlite_rows, self.args.sqlite_timeout
            ),
            commit_hash: None,
            revision: None,
            doc_date: None,
            title: None,
        };
        if let Some(existing) = lookup_document(self.conn, &document.path)? {
            if existing.matches(&document) {
                self.record(
                    &label,
                    IndexedFile {
                        status: "unchanged",
                        chunks: 0,
                    },
                );
                return Ok(());
            }
        }
        let extract = extract_sqlite(
            path,
            self.args.chunk_size,
            self.args.overlap,
            self.args.sqlite_rows,
            self.args.sqlite_timeout,
        )?;
        for warning in extract.warnings.clone() {
            self.warn(&label, &warning);
        }
        let chunks = self.store_seeds(&document, extract.chunks, None)?;
        let status = if chunks == 0 { "skipped" } else { "indexed" };
        self.record(&label, IndexedFile { status, chunks });
        Ok(())
    }

    fn index_archive(&mut self, path: &Path, format: ArchiveFormat) -> Result<()> {
        let label = path.to_string_lossy().to_string();
        if format == ArchiveFormat::TarZst && which("zstd").is_none() {
            self.warn(
                &label,
                "zstd executable not found; skipped .tar.zst archive (install zstd to index it)",
            );
            self.record(
                &label,
                IndexedFile {
                    status: "skipped",
                    chunks: 0,
                },
            );
            return Ok(());
        }

        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        let container_version = format!(
            "{ADAPTER_VERSION};max={};ext={}",
            self.args.max_archive_bytes,
            ext_filter_key(self.ext_filter.as_deref())
        );
        let container = DocumentRecord {
            path: label.clone(),
            hash: hash_bytes(&bytes),
            size: bytes.len() as i64,
            modified: file_mtime(path),
            indexed_at: unix_now(),
            kind: "archive".to_string(),
            source: "archive".to_string(),
            extension: archive_format_label(format).to_string(),
            adapter_version: container_version,
            commit_hash: None,
            revision: None,
            doc_date: None,
            title: None,
        };
        if let Some(existing) = lookup_document(self.conn, &container.path)? {
            if existing.matches(&container) {
                self.record(
                    &label,
                    IndexedFile {
                        status: "unchanged",
                        chunks: 0,
                    },
                );
                return Ok(());
            }
        }

        let read = read_archive_entries(
            path,
            &bytes,
            format,
            self.args.max_archive_bytes,
            self.ext_filter.as_deref(),
        )?;
        for warning in &read.warnings {
            self.warn(&label, warning);
        }

        let prefix = format!("{label}!");
        let mut seen: HashSet<String> = HashSet::new();
        for name in &read.all_names {
            seen.insert(format!("{prefix}{name}"));
        }
        let mut entry_errors = read.entry_errors;

        for entry in &read.selected {
            let entry_path = format!("{prefix}{}", entry.name);
            seen.insert(entry_path.clone());
            let extension = extension_of_label(&entry.name);
            let rich = is_rich_document_extension(&extension);
            if !rich
                && (is_binary_content(&entry.bytes) || std::str::from_utf8(&entry.bytes).is_err())
            {
                self.warn(&entry_path, "skipped binary or non-UTF-8 archive entry");
                let _ = delete_document_if_source(self.conn, &entry_path, "archive")?;
                continue;
            }
            let document = DocumentRecord {
                path: entry_path.clone(),
                hash: hash_bytes(&entry.bytes),
                size: entry.bytes.len() as i64,
                modified: file_mtime(path),
                indexed_at: unix_now(),
                kind: content_kind_for_extension(&extension).to_string(),
                source: "archive".to_string(),
                extension,
                adapter_version: ADAPTER_VERSION.to_string(),
                commit_hash: None,
                revision: None,
                doc_date: None,
                title: None,
            };
            match self.prepare_content_document(document, &entry.bytes, &entry_path) {
                Ok(None) => self.record(
                    &entry_path,
                    IndexedFile {
                        status: "unchanged",
                        chunks: 0,
                    },
                ),
                Ok(Some((document, seeds))) => {
                    // Embedding/provider/DB errors propagate: only adapter
                    // extraction failures are downgraded to per-entry warnings.
                    let chunks = self.store_seeds(&document, seeds, Some(entry.name.clone()))?;
                    let status = if chunks == 0 { "skipped" } else { "indexed" };
                    self.record(&entry_path, IndexedFile { status, chunks });
                }
                Err(error) => {
                    entry_errors = true;
                    self.warn(&entry_path, &format!("archive entry: {error}"));
                }
            }
        }

        if read.complete {
            for existing in list_document_paths_by_source(self.conn, "archive")? {
                if existing.starts_with(&prefix) && !seen.contains(&existing) {
                    let _ = delete_document_if_source(self.conn, &existing, "archive")?;
                }
            }
        }

        if !entry_errors {
            self.store_seeds(&container, Vec::new(), None)?;
            self.record(
                &label,
                IndexedFile {
                    status: "indexed",
                    chunks: 0,
                },
            );
        }
        Ok(())
    }

    fn index_git_repo(&mut self, repo: &Path) -> Result<()> {
        let label = repo.to_string_lossy().to_string();
        let revision = self.args.git_revision.trim().to_string();
        let commit = git_resolve_revision(repo, &revision)?;
        let commit_time = git_commit_time(repo, &commit)?;
        let listing = git_list_files(repo, &revision, &commit)?;
        if listing.invalid_names > 0 {
            self.warn(
                &label,
                &format!(
                    "skipped {} tracked file(s) with non-UTF-8 paths",
                    listing.invalid_names
                ),
            );
        }

        let mut seen: HashSet<String> = HashSet::new();
        for relative in &listing.files {
            let path_string = git_document_path(repo, relative);
            seen.insert(path_string.clone());
            if same_file_path(Path::new(&path_string), &self.args.db) {
                continue;
            }
            let extension = extension_of_label(relative);
            if !is_indexable_extension(&extension) {
                continue;
            }
            if let Some(filter) = &self.ext_filter {
                if !filter.iter().any(|candidate| candidate == &extension) {
                    continue;
                }
            }
            let bytes = match git_show(repo, &commit, relative) {
                Ok(bytes) => bytes,
                Err(error) => {
                    self.warn(&path_string, &error.to_string());
                    continue;
                }
            };
            if bytes.len() as u64 > MAX_GIT_FILE_BYTES {
                self.warn(
                    &path_string,
                    &format!("skipped git file larger than {} bytes", MAX_GIT_FILE_BYTES),
                );
                continue;
            }
            if !is_rich_document_extension(&extension)
                && (is_binary_content(&bytes) || std::str::from_utf8(&bytes).is_err())
            {
                self.warn(&path_string, "skipped binary or non-UTF-8 tracked file");
                let _ = delete_document_if_source(self.conn, &path_string, "git")?;
                continue;
            }
            let document = DocumentRecord {
                path: path_string.clone(),
                hash: hash_bytes(&bytes),
                size: bytes.len() as i64,
                modified: commit_time,
                indexed_at: unix_now(),
                kind: content_kind_for_extension(&extension).to_string(),
                source: "git".to_string(),
                extension,
                adapter_version: ADAPTER_VERSION.to_string(),
                commit_hash: Some(commit.clone()),
                revision: Some(revision.clone()),
                doc_date: None,
                title: None,
            };
            match self.prepare_content_document(document, &bytes, &path_string) {
                Ok(None) => self.record(
                    &path_string,
                    IndexedFile {
                        status: "unchanged",
                        chunks: 0,
                    },
                ),
                Ok(Some((document, seeds))) => {
                    // Provider/DB errors are real failures; adapter errors were
                    // handled above as warnings so only those are per-file.
                    let chunks = self.store_seeds(&document, seeds, None)?;
                    let status = if chunks == 0 { "skipped" } else { "indexed" };
                    self.record(&path_string, IndexedFile { status, chunks });
                }
                Err(error) => {
                    self.warn(&path_string, &format!("git file '{relative}': {error}"));
                }
            }
        }

        // Remove documents for files that are no longer tracked at this
        // revision. Paths filtered out by --ext are in `seen` and are kept.
        for existing in list_document_paths_by_source(self.conn, "git")? {
            if Path::new(&existing).strip_prefix(repo).is_ok() && !seen.contains(&existing) {
                let _ = delete_document_if_source(self.conn, &existing, "git")?;
            }
        }
        Ok(())
    }

    /// Check whether a content blob is unchanged and otherwise extract it.
    /// `None` means the document is unchanged and already stored; git commit
    /// metadata is refreshed in that case.
    fn prepare_content_document(
        &mut self,
        mut document: DocumentRecord,
        bytes: &[u8],
        label: &str,
    ) -> Result<Option<(DocumentRecord, Vec<ChunkSeed>)>> {
        if let Some(existing) = lookup_document(self.conn, &document.path)? {
            if existing.matches(&document) {
                if document.source == "git" {
                    let commit_changed = existing.commit_hash.as_deref()
                        != document.commit_hash.as_deref()
                        || existing.revision.as_deref() != document.revision.as_deref();
                    if commit_changed {
                        update_git_metadata(
                            self.conn,
                            &document.path,
                            document.commit_hash.as_deref().unwrap_or_default(),
                            document.revision.as_deref().unwrap_or_default(),
                            document.modified,
                            unix_now(),
                        )?;
                    }
                }
                return Ok(None);
            }
        }
        let chunk_size = self.args.chunk_size;
        let overlap = self.args.overlap;
        let content = extract_content(bytes, &document.extension, label, chunk_size, overlap)?;
        for warning in content.warnings.clone() {
            self.warn(label, &warning);
        }
        document.title = content.title;
        document.doc_date = content.doc_date;
        Ok(Some((document, content.chunks)))
    }

    /// Embed (when enabled) and persist one document plus its chunks.
    fn store_seeds(
        &mut self,
        document: &DocumentRecord,
        seeds: Vec<ChunkSeed>,
        entry: Option<String>,
    ) -> Result<usize> {
        let chunk_count = seeds.len();
        let use_vectors = self.client.is_some() && chunk_count > 0;
        let vectors = if use_vectors {
            let texts: Vec<String> = seeds.iter().map(|seed| seed.text.clone()).collect();
            let client = self.client.expect("checked above");
            embed_chunks(client, self.embed_model, &texts)?
        } else {
            Vec::new()
        };
        if use_vectors && vectors.len() != chunk_count {
            bail!(
                "embedding provider returned {} vectors for {} chunks",
                vectors.len(),
                chunk_count
            );
        }

        let mut vector_iter = vectors.into_iter();
        let mut vector_dim = 0usize;
        let mut writes: Vec<ChunkWrite> = Vec::with_capacity(chunk_count);
        for seed in seeds {
            let vector = if use_vectors {
                match vector_iter.next() {
                    Some(vector) => Some(vector),
                    None => bail!(
                        "embedding provider returned fewer vectors than chunks for {}",
                        document.path
                    ),
                }
            } else {
                None
            };
            let (embedding, dim) = match vector {
                Some(vector) => {
                    if vector.is_empty() {
                        bail!("embedding provider returned an empty vector");
                    }
                    if vector_dim == 0 {
                        vector_dim = vector.len();
                        record_embed_dim(self.conn, vector_dim as i64)?;
                    } else if vector.len() != vector_dim {
                        bail!(
                            "embedding provider returned inconsistent dimensions ({} and {})",
                            vector.len(),
                            vector_dim
                        );
                    }
                    (encode_embedding(&vector), vector.len() as i64)
                }
                None => (Vec::new(), 0),
            };
            let location = format_location(
                &document.path,
                seed.page,
                seed.line_start,
                seed.line_end,
                seed.offset,
                seed.table.as_deref(),
                seed.column.as_deref(),
            );
            writes.push(ChunkWrite {
                path: document.path.clone(),
                text: seed.text,
                embedding,
                dim,
                kind: document.kind.clone(),
                page: seed.page,
                line_start: seed.line_start,
                line_end: seed.line_end,
                offset: seed.offset,
                entry: entry.clone(),
                table_name: seed.table,
                column_name: seed.column,
                row_id: seed.row_id,
                commit_hash: document.commit_hash.clone(),
                revision: document.revision.clone(),
                location,
            });
        }
        if use_vectors && vector_iter.next().is_some() {
            bail!(
                "embedding provider returned more vectors than chunks for {}",
                document.path
            );
        }
        replace_document(self.conn, document, &writes)?;
        Ok(chunk_count)
    }
}

fn ext_filter_key(ext_filter: Option<&[String]>) -> String {
    match ext_filter {
        None => "*".to_string(),
        Some(filter) => {
            let mut values: Vec<String> = filter.to_vec();
            values.sort();
            values.dedup();
            values.join(",")
        }
    }
}

// ---------------------------------------------------------------------------
// Query
// ---------------------------------------------------------------------------

fn run_query(args: &SearchQueryArgs, ctx: &TbxContext) -> Result<Vec<SearchHit>> {
    // Keyword-only queries do not create an AI client unless an answer is
    // requested. Hybrid/semantic still validate provider settings but make no
    // network call when the index has no embeddings.
    let client = if args.mode == SearchMode::Keyword && !args.answer {
        None
    } else {
        Some(args.ai.client()?)
    };
    run_query_inner(args, ctx, client.as_ref())
}

#[cfg(test)]
fn run_query_with_client(
    args: &SearchQueryArgs,
    ctx: &TbxContext,
    client: &AiClient,
) -> Result<Vec<SearchHit>> {
    run_query_inner(args, ctx, Some(client))
}

fn run_query_inner(
    args: &SearchQueryArgs,
    ctx: &TbxContext,
    client: Option<&AiClient>,
) -> Result<Vec<SearchHit>> {
    if args.top_k == 0 {
        bail!("--top-k must be greater than 0");
    }
    if !args.db.exists() {
        bail!(
            "database not found: {}; run `tbx search index` first",
            args.db.display()
        );
    }

    let filters = QueryFilters::from_args(args)?;
    let conn = open_db(&args.db)?;
    let semantic_available = has_embeddings(&conn)?;
    let use_semantic = match args.mode {
        SearchMode::Keyword => false,
        SearchMode::Semantic => {
            if !semantic_available {
                bail!(
                    "index contains no embeddings; rebuild it with embeddings or use --mode keyword"
                );
            }
            true
        }
        SearchMode::Hybrid => {
            if !semantic_available {
                emit_warning(
                    ctx,
                    None,
                    "index contains no embeddings; falling back to keyword (BM25) search",
                );
                false
            } else {
                true
            }
        }
    };

    let keyword_hits = if args.mode != SearchMode::Semantic {
        keyword_hits(&conn, &args.query, &filters)?
    } else {
        Vec::new()
    };

    let semantic_hits = if use_semantic {
        let query_vec = query_embedding(args, &conn, client)?;
        semantic_hits(&conn, &query_vec, &filters, args.min_score)?
    } else {
        Vec::new()
    };

    let mut hits = match args.mode {
        SearchMode::Keyword => keyword_hits,
        SearchMode::Semantic => semantic_hits,
        SearchMode::Hybrid => {
            if !use_semantic {
                // BM25-only fallback: report raw BM25 scores rather than RRF
                // ranks so keyword and fallback scores remain comparable.
                keyword_hits
            } else {
                hybrid_hits(keyword_hits, semantic_hits)
            }
        }
    };
    sort_hits(&mut hits);
    hits.truncate(args.top_k);

    if ctx.json {
        if hits.is_empty() {
            json_ok(&json!({ "status": "empty" }));
        }
        for hit in &hits {
            json_ok(&hit_json(hit));
        }
    } else if hits.is_empty() {
        ctx.say("No matches found.");
    } else {
        for (index, hit) in hits.iter().enumerate() {
            let location = hit_label(hit);
            ctx.say(&format!(
                "[{}] score={} {} (chunk {})",
                index + 1,
                format_score(hit.score),
                location,
                hit.chunk
            ));
            ctx.detail(&format!("    {}", snippet(&hit.text, 240)));
        }
    }

    if args.answer && !hits.is_empty() {
        let client = client.ok_or_else(|| {
            anyhow!("--answer requires an AI provider configuration; use --provider/--model")
        })?;
        let answer = answer_query(client, &args.query, &hits)?;
        if ctx.json {
            json_ok(&json!({
                "answer": answer,
                "citations": citations_json(&hits),
            }));
        } else {
            ctx.say(&format!("\nAnswer:\n{answer}"));
            ctx.say(&format!("\nSources:\n{}", citations_text(&hits)));
        }
    }

    Ok(hits)
}

fn query_embedding(
    args: &SearchQueryArgs,
    conn: &Connection,
    client: Option<&AiClient>,
) -> Result<Vec<f32>> {
    let stored_provider = meta_get(conn, "provider")?
        .ok_or_else(|| anyhow!("index has no provider metadata; rebuild it"))?;
    let stored_model = meta_get(conn, "embed_model")?
        .ok_or_else(|| anyhow!("index has no embedding model metadata; rebuild it"))?;
    let query_provider = args.ai.provider.to_string();
    if stored_provider != query_provider {
        bail!(
            "index was built with provider '{}', but query uses '{}'; pass --provider {} or rebuild the index",
            stored_provider,
            query_provider,
            stored_provider
        );
    }
    let model = args
        .embed_model
        .clone()
        .unwrap_or_else(|| stored_model.clone());
    if model != stored_model {
        bail!(
            "index was built with embedding model '{}', but query requested '{}'; use the same model or rebuild the index",
            stored_model,
            model
        );
    }
    let client = client.ok_or_else(|| {
        anyhow!("no AI client is configured for semantic search; use --mode keyword")
    })?;
    let query_embeddings = client.embed(&model, std::slice::from_ref(&args.query))?;
    let query_vec = query_embeddings
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("embedding provider returned no query vector"))?;
    if query_vec.is_empty() {
        bail!("embedding provider returned an empty query vector");
    }
    let stored_dim = meta_get(conn, "embed_dim")?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    if stored_dim > 0 && stored_dim != query_vec.len() as i64 {
        bail!(
            "embedding dimension mismatch: index has {stored_dim}, query embedding has {}; use the same embedding model or rebuild the index",
            query_vec.len()
        );
    }
    Ok(query_vec)
}

const STORED_CHUNK_SELECT: &str = "SELECT \
    COALESCE(NULLIF(c.path, ''), d.path) AS path, \
    c.chunk_index, c.text, c.embedding, c.dim, \
    COALESCE(NULLIF(c.kind, ''), d.kind, '') AS kind, \
    COALESCE(d.source, '') AS source, \
    COALESCE(d.extension, '') AS extension, \
    c.page, c.line_start, c.line_end, c.\"offset\", c.entry, \
    c.table_name, c.column_name, c.row_id, c.commit_hash, c.revision, c.location, \
    d.modified, d.doc_date";

fn map_stored_chunk(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredChunk> {
    Ok(StoredChunk {
        path: row.get(0)?,
        chunk_index: row.get(1)?,
        text: row.get(2)?,
        embedding: row.get(3)?,
        dim: row.get(4)?,
        kind: row.get(5)?,
        source: row.get(6)?,
        extension: row.get(7)?,
        page: row.get(8)?,
        line_start: row.get(9)?,
        line_end: row.get(10)?,
        offset: row.get(11)?,
        entry: row.get(12)?,
        table_name: row.get(13)?,
        column_name: row.get(14)?,
        row_id: row.get(15)?,
        commit_hash: row.get(16)?,
        revision: row.get(17)?,
        location: row.get(18)?,
        modified: row.get(19)?,
        doc_date: row.get(20)?,
        bm25: row.get(21)?,
    })
}

fn keyword_rows(conn: &Connection, query: &str) -> Result<Vec<StoredChunk>> {
    let Some(match_expression) = fts_query(query) else {
        return Ok(Vec::new());
    };
    let sql = format!(
        "{STORED_CHUNK_SELECT}, bm25(chunks_fts) AS bm25 \
         FROM chunks_fts \
         JOIN chunks c ON c.id = chunks_fts.rowid \
         JOIN documents d ON d.id = c.document_id \
         WHERE chunks_fts MATCH ?1"
    );
    let mut statement = conn.prepare(&sql).context("prepare FTS5 keyword query")?;
    let rows = statement
        .query_map(params![match_expression], map_stored_chunk)
        .context("search FTS5 index")?;
    let mut chunks = Vec::new();
    for row in rows {
        chunks.push(row.context("read FTS5 search row")?);
    }
    Ok(chunks)
}

fn semantic_rows(conn: &Connection) -> Result<Vec<StoredChunk>> {
    let sql = format!(
        "{STORED_CHUNK_SELECT}, NULL AS bm25 \
         FROM chunks c JOIN documents d ON d.id = c.document_id \
         WHERE c.dim > 0"
    );
    let mut statement = conn.prepare(&sql).context("prepare semantic query")?;
    let rows = statement
        .query_map([], map_stored_chunk)
        .context("read index chunks")?;
    let mut chunks = Vec::new();
    for row in rows {
        chunks.push(row.context("read index chunk")?);
    }
    Ok(chunks)
}

fn keyword_hits(conn: &Connection, query: &str, filters: &QueryFilters) -> Result<Vec<SearchHit>> {
    let mut hits = Vec::new();
    for stored in keyword_rows(conn, query)? {
        if !filters.matches(&stored) {
            continue;
        }
        // FTS5 bm25() ranks better matches with more negative values.
        let keyword_score = stored.bm25.map(|rank| (-rank) as f32).unwrap_or(0.0);
        let mut hit = hit_from_stored(&stored, keyword_score);
        hit.keyword_score = Some(keyword_score);
        hits.push(hit);
    }
    sort_hits(&mut hits);
    Ok(hits)
}

fn semantic_hits(
    conn: &Connection,
    query: &[f32],
    filters: &QueryFilters,
    min_score: f32,
) -> Result<Vec<SearchHit>> {
    let mut hits = Vec::new();
    for stored in semantic_rows(conn)? {
        if !filters.matches(&stored) {
            continue;
        }
        let dim = usize::try_from(stored.dim).context("negative embedding dimension")?;
        let embedding = decode_embedding(&stored.embedding, dim)?;
        if embedding.len() != query.len() {
            bail!(
                "embedding dimension mismatch for {} (chunk {}): index has {}, query has {}",
                stored.path,
                stored.chunk_index,
                embedding.len(),
                query.len()
            );
        }
        let score = cosine_similarity(query, &embedding);
        if score < min_score {
            continue;
        }
        let mut hit = hit_from_stored(&stored, score);
        hit.semantic_score = Some(score);
        hits.push(hit);
    }
    sort_hits(&mut hits);
    Ok(hits)
}

fn hybrid_hits(keyword_hits: Vec<SearchHit>, semantic_hits: Vec<SearchHit>) -> Vec<SearchHit> {
    if keyword_hits.is_empty() && semantic_hits.is_empty() {
        return Vec::new();
    }
    let keyword_ranking: Vec<String> = keyword_hits.iter().map(hit_key).collect();
    let semantic_ranking: Vec<String> = semantic_hits.iter().map(hit_key).collect();
    let mut by_key: BTreeMap<String, SearchHit> = BTreeMap::new();
    for hit in keyword_hits {
        by_key.insert(hit_key(&hit), hit);
    }
    for hit in semantic_hits {
        match by_key.get_mut(&hit_key(&hit)) {
            Some(existing) => existing.semantic_score = hit.semantic_score,
            None => {
                by_key.insert(hit_key(&hit), hit);
            }
        }
    }
    fuse_rrf(&[keyword_ranking, semantic_ranking], RRF_K)
        .into_iter()
        .filter_map(|(key, score)| {
            by_key.remove(&key).map(|mut hit| {
                hit.score = score;
                hit
            })
        })
        .collect()
}

fn hit_key(hit: &SearchHit) -> String {
    format!("{}\u{1f}{}", hit.path, hit.chunk)
}

fn hit_label(hit: &SearchHit) -> &str {
    if hit.location.is_empty() {
        &hit.path
    } else {
        &hit.location
    }
}

fn hit_from_stored(stored: &StoredChunk, score: f32) -> SearchHit {
    let location = stored
        .location
        .clone()
        .filter(|location| !location.is_empty())
        .unwrap_or_else(|| {
            format_location(
                &stored.path,
                stored.page,
                stored.line_start,
                stored.line_end,
                stored.offset,
                stored.table_name.as_deref(),
                stored.column_name.as_deref(),
            )
        });
    SearchHit {
        path: stored.path.clone(),
        chunk: stored.chunk_index,
        score,
        text: stored.text.clone(),
        location,
        kind: stored.kind.clone(),
        source: stored.source.clone(),
        extension: stored.extension.clone(),
        page: stored.page,
        line_start: stored.line_start,
        line_end: stored.line_end,
        offset: stored.offset,
        entry: stored.entry.clone(),
        table: stored.table_name.clone(),
        column: stored.column_name.clone(),
        row_id: stored.row_id,
        commit: stored.commit_hash.clone(),
        revision: stored.revision.clone(),
        semantic_score: None,
        keyword_score: None,
        doc_date: stored.doc_date,
        modified: stored.modified,
    }
}

fn sort_hits(hits: &mut [SearchHit]) {
    hits.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.path.cmp(&right.path))
            .then_with(|| left.chunk.cmp(&right.chunk))
    });
}

fn answer_query(client: &AiClient, query: &str, hits: &[SearchHit]) -> Result<String> {
    let mut context = String::new();
    for (index, hit) in hits.iter().enumerate() {
        context.push_str(&format!(
            "\n[{}] {} (chunk {})\n{}\n",
            index + 1,
            hit_label(hit),
            hit.chunk,
            hit.text
        ));
    }
    let prompt = format!(
        "Question: {query}\n\nContext:\n{context}\n\nAnswer using only the context above. Cite sources with the labels shown in the context, for example [notes.md#L12], [notes.md#L12-20] or [paper.pdf#page/3]."
    );
    let request = ChatRequest::text(prompt).with_system(
        "You are a helpful assistant for local document search. Answer using only the provided context.",
    );
    client.complete(&request)
}

fn citations_json(hits: &[SearchHit]) -> Vec<Value> {
    hits.iter()
        .enumerate()
        .map(|(index, hit)| {
            json!({
                "index": index + 1,
                "path": hit.path,
                "location": hit.location,
                "chunk": hit.chunk,
                "score": hit.score,
                "kind": hit.kind,
                "commit": hit.commit,
            })
        })
        .collect()
}

fn citations_text(hits: &[SearchHit]) -> String {
    hits.iter()
        .enumerate()
        .map(|(index, hit)| {
            format!(
                "[{}] {} (chunk {}, score {:.4})",
                index + 1,
                hit_label(hit),
                hit.chunk,
                hit.score
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// Query filters
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum PathPattern {
    Substring(String),
    Glob(String),
}

impl PathPattern {
    fn matches(&self, value: &str) -> bool {
        match self {
            Self::Substring(needle) => value.to_lowercase().contains(needle),
            Self::Glob(pattern) => glob_match(pattern, &value.to_lowercase()),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct QueryFilters {
    types: Vec<String>,
    extensions: Vec<String>,
    path: Option<PathPattern>,
    since: Option<i64>,
    git_revision: Option<String>,
    commit: Option<String>,
}

impl QueryFilters {
    fn from_args(args: &SearchQueryArgs) -> Result<Self> {
        let types = args
            .types
            .as_deref()
            .map(parse_extensions)
            .unwrap_or_default();
        let extensions = args
            .ext
            .as_deref()
            .map(parse_extensions)
            .unwrap_or_default();
        let since = match &args.since {
            Some(value) => Some(parse_date_utc(value).ok_or_else(|| {
                anyhow!(
                    "invalid --since date '{}'; use YYYY-MM-DD or an RFC 3339 timestamp",
                    value
                )
            })?),
            None => None,
        };
        let path = args.path.as_deref().map(|value| {
            let lowered = value.to_lowercase();
            if lowered.contains('*') || lowered.contains('?') {
                PathPattern::Glob(lowered)
            } else {
                PathPattern::Substring(lowered)
            }
        });
        let git_revision = args
            .git_revision
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let commit = args
            .commit
            .as_deref()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        Ok(Self {
            types,
            extensions,
            path,
            since,
            git_revision,
            commit,
        })
    }

    fn matches(&self, chunk: &StoredChunk) -> bool {
        if !self.types.is_empty()
            && !self.types.iter().any(|candidate| {
                candidate == &chunk.kind
                    || candidate == &chunk.source
                    || candidate == &chunk.extension
            })
        {
            return false;
        }
        if !self.extensions.is_empty()
            && !self
                .extensions
                .iter()
                .any(|candidate| candidate == &chunk.extension)
        {
            return false;
        }
        if let Some(pattern) = &self.path {
            let location = chunk.location.as_deref().unwrap_or(&chunk.path);
            if !pattern.matches(&chunk.path) && !pattern.matches(location) {
                return false;
            }
        }
        if let Some(since) = self.since {
            let date = chunk.doc_date.unwrap_or(chunk.modified);
            if date < since {
                return false;
            }
        }
        if let Some(revision) = &self.git_revision {
            let matches_revision = chunk
                .revision
                .as_deref()
                .is_some_and(|value| value == revision || value.eq_ignore_ascii_case(revision));
            let matches_commit = chunk.commit_hash.as_deref().is_some_and(|value| {
                value
                    .to_ascii_lowercase()
                    .starts_with(&revision.to_ascii_lowercase())
            });
            if !matches_revision && !matches_commit {
                return false;
            }
        }
        if let Some(commit) = &self.commit {
            if !chunk
                .commit_hash
                .as_deref()
                .is_some_and(|value| value.to_ascii_lowercase().starts_with(commit))
            {
                return false;
            }
        }
        true
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut pattern_index, mut text_index) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;
    while text_index < text.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == '?' || pattern[pattern_index] == text[text_index])
        {
            pattern_index += 1;
            text_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            star = Some(pattern_index);
            pattern_index += 1;
            star_text = text_index;
        } else if let Some(star_index) = star {
            pattern_index = star_index + 1;
            star_text += 1;
            text_index = star_text;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

// ---------------------------------------------------------------------------
// Output formatting and small helpers
// ---------------------------------------------------------------------------

fn hit_json(hit: &SearchHit) -> Value {
    json!({
        "path": hit.path,
        "chunk": hit.chunk,
        "score": hit.score,
        "text": hit.text,
        "kind": hit.kind,
        "source": hit.source,
        "extension": hit.extension,
        "semantic_score": hit.semantic_score,
        "keyword_score": hit.keyword_score,
        "doc_date": hit.doc_date,
        "modified": hit.modified,
        "location": {
            "label": hit.location,
            "page": hit.page,
            "line_start": hit.line_start,
            "line_end": hit.line_end,
            "offset": hit.offset,
            "commit": hit.commit,
            "revision": hit.revision,
            "table": hit.table,
            "column": hit.column,
            "row_id": hit.row_id,
            "kind": hit.kind,
            "entry": hit.entry,
        },
    })
}

fn emit_index_line(ctx: &TbxContext, label: &str, status: &str, chunks: usize) {
    if ctx.json {
        json_ok(&json!({
            "path": label,
            "chunks": chunks,
            "status": status,
        }));
    } else {
        ctx.detail(&format!("[{}] {} ({} chunk(s))", status, label, chunks));
    }
}

fn emit_error(ctx: &TbxContext, label: &str, error: &str) {
    if ctx.json {
        json_error(
            &json!({
                "path": label,
                "status": "error",
                "error": error,
            }),
            error,
        );
    } else {
        ctx.say(&format!("error: {label}: {error}"));
    }
}

fn emit_warning(ctx: &TbxContext, label: Option<&str>, message: &str) {
    if ctx.json {
        let mut data = json!({
            "status": "warning",
            "warning": message,
        });
        if let Some(label) = label {
            data["path"] = json!(label);
        }
        tbx_core::json::emit_json(&data, true, &[message.to_string()], &[]);
    } else if let Some(label) = label {
        ctx.say(&format!("warning: {label}: {message}"));
    } else {
        ctx.say(&format!("warning: {message}"));
    }
}

fn emit_empty(ctx: &TbxContext) {
    if ctx.json {
        json_ok(&json!({ "status": "empty" }));
    } else {
        ctx.say("No text files matched.");
    }
}

fn embed_chunks(client: &AiClient, model: &str, chunks: &[String]) -> Result<Vec<Vec<f32>>> {
    let mut embeddings = Vec::with_capacity(chunks.len());
    for batch in chunks.chunks(EMBED_BATCH) {
        let mut vectors = client.embed(model, batch)?;
        if vectors.len() != batch.len() {
            bail!(
                "embedding provider returned {} vectors for {} inputs",
                vectors.len(),
                batch.len()
            );
        }
        embeddings.append(&mut vectors);
    }
    Ok(embeddings)
}

fn encode_embedding(embedding: &[f32]) -> Vec<u8> {
    embedding
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn decode_embedding(bytes: &[u8], dim: usize) -> Result<Vec<f32>> {
    let expected = dim.saturating_mul(4);
    if bytes.len() != expected {
        bail!(
            "corrupt embedding blob: expected {expected} bytes, got {}",
            bytes.len()
        );
    }
    let mut embedding = Vec::with_capacity(dim);
    for chunk in bytes.as_chunks::<4>().0 {
        embedding.push(f32::from_le_bytes(*chunk));
    }
    Ok(embedding)
}

fn cosine_similarity(left: &[f32], right: &[f32]) -> f32 {
    let mut dot = 0.0f32;
    let mut left_norm = 0.0f32;
    let mut right_norm = 0.0f32;
    for (a, b) in left.iter().zip(right) {
        dot += a * b;
        left_norm += a * a;
        right_norm += b * b;
    }
    let denominator = left_norm.sqrt() * right_norm.sqrt();
    if denominator == 0.0 {
        0.0
    } else {
        dot / denominator
    }
}

fn snippet(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut output: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        output.push('…');
    }
    output
}

fn format_score(score: f32) -> String {
    if score != 0.0 && score.abs() < 0.001 {
        format!("{score:.2e}")
    } else {
        format!("{score:.4}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tbx_ai_core::AiProvider;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct FakeProvider;

    impl AiProvider for FakeProvider {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn complete(&self, _request: &ChatRequest) -> Result<String> {
            Ok("fake answer".to_string())
        }

        fn embed(&self, _model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
            Ok(inputs
                .iter()
                .map(|input| {
                    let lower = input.to_ascii_lowercase();
                    if lower.contains("rust") {
                        vec![1.0, 0.0]
                    } else if lower.contains("cooking") {
                        vec![0.0, 1.0]
                    } else {
                        vec![0.5, 0.5]
                    }
                })
                .collect())
        }
    }

    fn tmpdir(name: &str) -> PathBuf {
        let counter = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "tbx-search-test-{name}-{}-{counter}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ai_options() -> AiOptions {
        AiOptions {
            provider: crate::ai::ProviderArg::Ollama,
            model: None,
            base_url: None,
            timeout: 120,
            local_only: false,
            temperature: None,
            max_tokens: None,
        }
    }

    fn test_ctx() -> TbxContext {
        TbxContext {
            dry_run: false,
            quiet: true,
            verbose: false,
            json: false,
            continue_on_error: false,
        }
    }

    fn fake_client() -> AiClient {
        AiClient::from_provider(Box::new(FakeProvider))
    }

    fn index_args(dir: &Path, db: &Path) -> SearchIndexArgs {
        SearchIndexArgs {
            paths: vec![dir.to_path_buf()],
            db: db.to_path_buf(),
            recursive: true,
            ext: None,
            chunk_size: 100,
            overlap: 20,
            embed_model: None,
            git_revision: "HEAD".to_string(),
            no_embeddings: false,
            max_archive_bytes: DEFAULT_MAX_ARCHIVE_BYTES,
            sqlite_rows: DEFAULT_SQLITE_ROWS,
            sqlite_timeout: DEFAULT_SQLITE_TIMEOUT,
            ai: ai_options(),
        }
    }

    fn query_args(db: &Path, query: &str) -> SearchQueryArgs {
        SearchQueryArgs {
            query: query.to_string(),
            db: db.to_path_buf(),
            top_k: 5,
            min_score: 0.5,
            mode: SearchMode::Hybrid,
            types: None,
            ext: None,
            path: None,
            since: None,
            git_revision: None,
            commit: None,
            answer: false,
            embed_model: None,
            ai: ai_options(),
        }
    }

    fn keyword_query(db: &Path, query: &str) -> SearchQueryArgs {
        let mut args = query_args(db, query);
        args.mode = SearchMode::Keyword;
        args.min_score = 0.0;
        args.top_k = 20;
        args
    }

    fn run_keyword(db: &Path, query: &str) -> Vec<SearchHit> {
        run_query_inner(&keyword_query(db, query), &test_ctx(), None).unwrap()
    }

    #[test]
    fn chunks_text_with_overlap_and_unicode() {
        assert_eq!(
            chunk_text("abcdefghij", 4, 2),
            vec!["abcd", "cdef", "efgh", "ghij"]
        );
        assert_eq!(chunk_text("héllo", 3, 1), vec!["hél", "llo"]);
    }

    #[test]
    fn encodes_and_decodes_embeddings() {
        let values = vec![0.25, -1.5, 3.0];
        let encoded = encode_embedding(&values);
        assert_eq!(decode_embedding(&encoded, values.len()).unwrap(), values);
        assert!(decode_embedding(&encoded, values.len() + 1).is_err());
    }

    #[test]
    fn cosine_similarity_handles_parallel_and_orthogonal_vectors() {
        assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
    }

    #[test]
    fn indexes_and_queries_with_semantic_scores() {
        let dir = tmpdir("index-query");
        let db = dir.join("test.db");
        fs::write(dir.join("rust.md"), "Rust ownership and borrowing").unwrap();
        fs::write(dir.join("cooking.txt"), "A recipe for cooking pasta").unwrap();

        let index = index_args(&dir, &db);
        let client = fake_client();
        let ctx = test_ctx();
        run_index_with_client(&index, &ctx, &client).unwrap();

        let mut query = query_args(&db, "rust");
        query.mode = SearchMode::Semantic;
        let hits = run_query_with_client(&query, &ctx, &client).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].path.ends_with("rust.md"));
        assert!(hits[0].score > 0.9);

        query.query = "cooking".to_string();
        let hits = run_query_with_client(&query, &ctx, &client).unwrap();
        assert!(hits[0].path.ends_with("cooking.txt"));
    }

    #[test]
    fn skips_unchanged_files_on_reindex() {
        let dir = tmpdir("unchanged");
        let db = dir.join("test.db");
        fs::write(dir.join("notes.txt"), "Some notes about rust").unwrap();

        let index = index_args(&dir, &db);
        let client = fake_client();
        let ctx = test_ctx();
        run_index_with_client(&index, &ctx, &client).unwrap();
        run_index_with_client(&index, &ctx, &client).unwrap();

        let conn = open_db(&db).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM documents", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
        let chunks: i64 = conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(chunks, 1);
    }

    #[test]
    fn stores_metadata_and_rejects_model_mismatch() {
        let dir = tmpdir("metadata");
        let db = dir.join("test.db");
        fs::write(dir.join("notes.txt"), "Some notes about rust").unwrap();

        let index = index_args(&dir, &db);
        let client = fake_client();
        let ctx = test_ctx();
        run_index_with_client(&index, &ctx, &client).unwrap();

        let mut query = query_args(&db, "rust");
        query.embed_model = Some("another-model".to_string());
        let error = run_query_with_client(&query, &ctx, &client).unwrap_err();
        assert!(error.to_string().contains("embedding model"));
    }

    #[test]
    fn answer_uses_retrieved_context() {
        let hits = vec![SearchHit {
            path: "notes.md".to_string(),
            chunk: 0,
            score: 0.9,
            text: "The API key is stored in an environment variable.".to_string(),
            location: "notes.md#L1".to_string(),
            kind: "text".to_string(),
            source: "text".to_string(),
            extension: "md".to_string(),
            page: None,
            line_start: Some(1),
            line_end: Some(1),
            offset: Some(0),
            entry: None,
            table: None,
            column: None,
            row_id: None,
            commit: None,
            revision: None,
            semantic_score: None,
            keyword_score: None,
            doc_date: None,
            modified: 0,
        }];
        let answer = answer_query(&fake_client(), "where is the key", &hits).unwrap();
        assert_eq!(answer, "fake answer");
    }

    #[test]
    fn hybrid_fuses_keyword_and_semantic_rankings() {
        let dir = tmpdir("hybrid");
        let db = dir.join("test.db");
        fs::write(dir.join("rust.md"), "Rust ownership and borrowing").unwrap();
        fs::write(dir.join("cooking.txt"), "A recipe for cooking pasta").unwrap();

        let index = index_args(&dir, &db);
        let ctx = test_ctx();
        let client = fake_client();
        run_index_with_client(&index, &ctx, &client).unwrap();

        let mut query = query_args(&db, "rust");
        query.mode = SearchMode::Hybrid;
        query.min_score = 0.0;
        query.top_k = 10;
        let hits = run_query_with_client(&query, &ctx, &client).unwrap();
        assert_eq!(hits.len(), 2);
        let rust = hits
            .iter()
            .find(|hit| hit.path.ends_with("rust.md"))
            .unwrap();
        let cooking = hits
            .iter()
            .find(|hit| hit.path.ends_with("cooking.txt"))
            .unwrap();
        assert!(rust.keyword_score.is_some());
        assert!(rust.semantic_score.is_some());
        assert!(rust.score > 0.0 && rust.score < 0.1);
        assert!(cooking.keyword_score.is_none());
        assert!(cooking.semantic_score.is_some());
        assert!(hits[0].path.ends_with("rust.md"));
    }

    #[test]
    fn keyword_and_hybrid_fallback_work_without_embeddings() {
        let dir = tmpdir("keyword-only");
        let db = dir.join("test.db");
        fs::write(dir.join("notes.txt"), "Rust ownership notes\nSecond line\n").unwrap();

        let mut index = index_args(&dir, &db);
        index.no_embeddings = true;
        let ctx = test_ctx();
        run_index_with_client(&index, &ctx, &fake_client()).unwrap();

        // Keyword mode works with no client at all.
        let hits = run_query_inner(&keyword_query(&db, "rust"), &ctx, None).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].location.contains("#L1-2"));
        assert!(hits[0].keyword_score.is_some());
        assert!(hits[0].semantic_score.is_none());

        // Default hybrid on a keyword-only index falls back to BM25.
        let mut query = query_args(&db, "rust");
        query.mode = SearchMode::Hybrid;
        query.min_score = 0.0;
        query.top_k = 10;
        let hits = run_query_with_client(&query, &ctx, &fake_client()).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].semantic_score.is_none());
        assert!(hits[0].keyword_score.is_some());

        // Semantic mode reports the missing embeddings clearly.
        let mut semantic = query_args(&db, "rust");
        semantic.mode = SearchMode::Semantic;
        let error = run_query_with_client(&semantic, &ctx, &fake_client()).unwrap_err();
        assert!(error.to_string().contains("no embeddings"));
    }

    #[test]
    fn indexes_archives_sqlite_and_html_with_locations() {
        let dir = tmpdir("formats");
        let db = dir.join("index.db");
        fs::write(dir.join("notes.txt"), "Rust ownership notes\n").unwrap();
        fs::write(
            dir.join("page.html"),
            "<html><body><h1>Rust</h1><p>ownership and borrowing</p></body></html>",
        )
        .unwrap();

        let zip_path = dir.join("bundle.zip");
        {
            let file = fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("docs/guide.md", options).unwrap();
            writer
                .write_all(b"Archive rust guide\nSecond line\n")
                .unwrap();
            writer.finish().unwrap();
        }

        let sqlite_path = dir.join("facts.sqlite");
        {
            let conn = Connection::open(&sqlite_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE facts (id INTEGER PRIMARY KEY, body TEXT, blob_col BLOB);
                 INSERT INTO facts (body, blob_col) VALUES ('sqlite rust fact', X'00FF');",
            )
            .unwrap();
        }

        let mut index = index_args(&dir, &db);
        index.no_embeddings = true;
        let ctx = test_ctx();
        run_index_with_client(&index, &ctx, &fake_client()).unwrap();

        let hits = run_keyword(&db, "rust");
        let labels: Vec<&str> = hits.iter().map(|hit| hit.path.as_str()).collect();
        let find = |needle: &str| {
            hits.iter()
                .find(|hit| hit.path.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle} in {labels:?}"))
        };

        let text = find("notes.txt");
        assert_eq!(text.kind, "text");
        assert!(text.location.contains("notes.txt#L1"), "{}", text.location);

        let guide = find("bundle.zip!docs/guide.md");
        assert_eq!(guide.source, "archive");
        assert_eq!(guide.entry.as_deref(), Some("docs/guide.md"));
        assert_eq!(guide.kind, "text");
        assert!(
            guide.location.contains("bundle.zip!docs/guide.md#L1-2"),
            "{}",
            guide.location
        );

        let sqlite = find("facts.sqlite");
        assert_eq!(sqlite.kind, "sqlite");
        assert_eq!(sqlite.source, "sqlite");
        assert_eq!(sqlite.table.as_deref(), Some("facts"));
        assert_eq!(sqlite.column.as_deref(), Some("body"));
        assert_eq!(sqlite.row_id, Some(1));
        assert!(
            sqlite.location.ends_with("#facts/body"),
            "{}",
            sqlite.location
        );

        let html = find("page.html");
        assert_eq!(html.kind, "html");
        assert_eq!(html.source, "document");
        assert!(html.location.contains("page.html#L"), "{}", html.location);

        // Type filter.
        let mut by_type = keyword_query(&db, "rust");
        by_type.types = Some(vec!["sqlite".to_string()]);
        let only_sqlite = run_query_inner(&by_type, &ctx, None).unwrap();
        assert_eq!(only_sqlite.len(), 1);
        assert_eq!(only_sqlite[0].kind, "sqlite");

        // Extension filter (md only matches the archive entry).
        let mut by_ext = keyword_query(&db, "rust");
        by_ext.ext = Some(vec!["md".to_string()]);
        let only_md = run_query_inner(&by_ext, &ctx, None).unwrap();
        assert!(!only_md.is_empty());
        assert!(only_md.iter().all(|hit| hit.extension == "md"));
        assert!(only_md
            .iter()
            .any(|hit| hit.path.ends_with("bundle.zip!docs/guide.md")));

        // Path filter on the container path.
        let mut by_path = keyword_query(&db, "rust");
        by_path.path = Some("bundle.zip".to_string());
        let only_zip = run_query_inner(&by_path, &ctx, None).unwrap();
        assert!(only_zip.iter().all(|hit| hit.path.contains("bundle.zip")));

        // Since filter.
        let mut future = keyword_query(&db, "rust");
        future.since = Some("2999-01-01".to_string());
        assert!(run_query_inner(&future, &ctx, None).unwrap().is_empty());
        let mut past = keyword_query(&db, "rust");
        past.since = Some("1970-01-01".to_string());
        assert!(!run_query_inner(&past, &ctx, None).unwrap().is_empty());
        let mut invalid = keyword_query(&db, "rust");
        invalid.since = Some("not-a-date".to_string());
        assert!(run_query_inner(&invalid, &ctx, None)
            .unwrap_err()
            .to_string()
            .contains("--since"));
    }

    #[test]
    fn glob_and_substring_path_matching() {
        assert!(glob_match("docs/*.md", "docs/guide.md"));
        // `*` matches across directory separators, so a glob also works
        // against a full indexed path/location.
        assert!(glob_match("docs/*.md", "docs/nested/guide.md"));
        assert!(glob_match("*/src/*.rs", "/work/repo/src/lib.rs"));
        assert!(glob_match("*rust*", "src/rustlib.rs"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("*.pdf", "docs/guide.md"));
    }

    fn git(repo: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn git_adapter_indexes_tracked_files_at_revision() {
        if which("git").is_none() {
            return;
        }
        let dir = tmpdir("git");
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);

        fs::write(repo.join("notes.md"), "first rust feature\n").unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/lib.rs"), "pub fn rust() {}\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let first = git(&repo, &["rev-parse", "HEAD"]);

        fs::write(repo.join("notes.md"), "second new feature\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "second"]);
        let second = git(&repo, &["rev-parse", "HEAD"]);

        let db = dir.join("index.db");
        let ctx = test_ctx();

        // Index an older revision.
        let mut index = index_args(&repo, &db);
        index.recursive = false;
        index.no_embeddings = true;
        index.git_revision = "HEAD~1".to_string();
        run_index_with_client(&index, &ctx, &fake_client()).unwrap();
        let hits = run_keyword(&db, "rust");
        let notes = hits
            .iter()
            .find(|hit| hit.path.ends_with("notes.md"))
            .expect("notes.md at HEAD~1");
        assert!(notes.text.contains("first rust feature"));
        assert!(notes.location.contains("notes.md#L1"));
        assert_eq!(notes.commit.as_deref(), Some(first.as_str()));
        assert_eq!(notes.revision.as_deref(), Some("HEAD~1"));
        assert_eq!(notes.source, "git");
        assert_eq!(notes.kind, "text");
        assert!(run_keyword(&db, "new").is_empty());

        // Re-index HEAD: notes.md changes, src/lib.rs is unchanged content
        // but gets refreshed commit metadata.
        let mut index = index_args(&repo, &db);
        index.recursive = false;
        index.no_embeddings = true;
        index.git_revision = "HEAD".to_string();
        run_index_with_client(&index, &ctx, &fake_client()).unwrap();
        let hits = run_keyword(&db, "rust");
        assert!(!hits.iter().any(|hit| hit.path.ends_with("notes.md")));
        let lib = hits
            .iter()
            .find(|hit| hit.path.ends_with("src/lib.rs"))
            .expect("src/lib.rs at HEAD");
        assert_eq!(lib.commit.as_deref(), Some(second.as_str()));
        assert_eq!(lib.revision.as_deref(), Some("HEAD"));
        let new_hits = run_keyword(&db, "new");
        let notes = new_hits
            .iter()
            .find(|hit| hit.path.ends_with("notes.md"))
            .expect("notes.md at HEAD");
        assert!(notes.text.contains("second new feature"));
        assert_eq!(notes.commit.as_deref(), Some(second.as_str()));

        // Commit prefix and git revision filters.
        let mut by_commit = keyword_query(&db, "new");
        by_commit.commit = Some(second[..8.min(second.len())].to_string());
        let filtered = run_query_inner(&by_commit, &ctx, None).unwrap();
        assert!(!filtered.is_empty());
        assert!(filtered.iter().all(|hit| {
            hit.commit
                .as_deref()
                .is_some_and(|commit| commit.starts_with(&second[..8]))
        }));

        let mut by_revision = keyword_query(&db, "new");
        by_revision.git_revision = Some("HEAD".to_string());
        assert!(!run_query_inner(&by_revision, &ctx, None)
            .unwrap()
            .is_empty());

        let mut by_type = keyword_query(&db, "new");
        by_type.types = Some(vec!["git".to_string()]);
        let git_hits = run_query_inner(&by_type, &ctx, None).unwrap();
        assert!(!git_hits.is_empty());
        assert!(git_hits.iter().all(|hit| hit.source == "git"));

        let conn = open_db(&db).unwrap();
        let (source, commit): (String, Option<String>) = conn
            .query_row(
                "SELECT source, commit_hash FROM documents WHERE path LIKE '%notes.md'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(source, "git");
        assert_eq!(commit.as_deref(), Some(second.as_str()));
    }
}
