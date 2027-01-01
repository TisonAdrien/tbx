//! Local semantic search over text files using embeddings stored in SQLite.

use crate::ai::AiOptions;
use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, Subcommand};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tbx_ai_core::{AiClient, ChatRequest, Provider};
use tbx_core::{json_error, json_ok, progress_bar, Context as TbxContext, Tool};
use walkdir::WalkDir;

const DEFAULT_CHUNK_SIZE: usize = 1000;
const DEFAULT_OVERLAP: usize = 200;
const EMBED_BATCH: usize = 64;

const SUPPORTED_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "rst", "adoc", "org", "tex", "log", "csv", "tsv", "json", "yaml",
    "yml", "toml", "ini", "cfg", "conf", "html", "htm", "xml", "css", "scss", "sql", "sh", "bash",
    "zsh", "fish", "rs", "py", "js", "ts", "tsx", "jsx", "c", "h", "cpp", "hpp", "java", "go",
    "rb", "php", "lua",
];

#[derive(Subcommand, Debug)]
pub enum SearchCmd {
    /// Index text files into a SQLite database of embeddings
    #[command(
        long_about = "Index text files into a SQLite database of embeddings.\n\n\
        Examples:\n  \
        tbx search index -r notes/                           # index a directory\n  \
        tbx search index --ext md,txt notes/                # filter extensions\n  \
        tbx search index --db my.db --chunk-size 800 notes/ # custom database\n  \
        tbx --dry-run search index -r notes/                # preview\n\n\
        Text files are split into overlapping chunks and embedded with the \
        configured provider. Unchanged files are skipped. The embedding model \
        and chunking settings are recorded in the database and must match on \
        subsequent index/query runs.\n\
        --json emits one JSON object per file: \
        {\"path\",\"chunks\",\"status\"} or {\"path\",\"status\":\"error\",\"error\"}."
    )]
    Index(SearchIndexArgs),
    /// Search indexed text by semantic similarity
    #[command(long_about = "Search indexed text by semantic similarity.\n\n\
        Examples:\n  \
        tbx search query 'how does authentication work'      # top 5 results\n  \
        tbx search query --top-k 10 --json 'database config' # JSONL results\n  \
        tbx search query --answer 'where is the API key set?'  # AI answer\n  \
        tbx search query --db my.db --provider openai 'query'\n\n\
        The query is embedded with the same model/provider used to build the \
        index. --answer asks the chat model to answer from the best chunks.\n\
        --json emits one object per hit: \
        {\"path\",\"chunk\",\"score\",\"text\"}; --answer adds \
        {\"answer\"} as a final line.")]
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

    /// Comma-separated extension filter (default: common text extensions)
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

    /// Minimum cosine similarity score
    #[arg(long, default_value_t = 0.0)]
    pub min_score: f32,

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
        "Local semantic search over text files using embeddings stored in SQLite"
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
    chunks: usize,
}

#[derive(Debug, Clone)]
struct SearchHit {
    path: String,
    chunk: i64,
    score: f32,
    text: String,
}

#[derive(Debug)]
struct IndexedFile {
    status: &'static str,
    chunks: usize,
}

struct StoredChunk {
    path: String,
    chunk_index: i64,
    text: String,
    embedding: Vec<u8>,
    dim: i64,
}

fn run_index(args: &SearchIndexArgs, ctx: &TbxContext) -> Result<()> {
    let client = args.ai.client()?;
    run_index_with_client(args, ctx, &client)
}

fn run_index_with_client(
    args: &SearchIndexArgs,
    ctx: &TbxContext,
    client: &AiClient,
) -> Result<()> {
    if args.chunk_size == 0 {
        bail!("--chunk-size must be greater than 0");
    }
    if args.overlap >= args.chunk_size {
        bail!("--overlap must be smaller than --chunk-size");
    }

    let files = collect_files(&args.paths, args.recursive, args.ext.as_deref())?;
    let provider: Provider = args.ai.provider.into();
    let embed_model = args
        .embed_model
        .clone()
        .unwrap_or_else(|| provider.default_embedding_model().to_string());

    if files.is_empty() {
        emit_empty(ctx);
        return Ok(());
    }

    if ctx.dry_run {
        return preview_index(args, ctx, &files, &embed_model);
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
        args.ai.provider.to_string().as_str(),
        &embed_model,
        args.chunk_size,
        args.overlap,
    )?;

    let report = index_files(args, ctx, &conn, client, &embed_model, &files)?;

    if !ctx.json {
        ctx.say(&format!(
            "Indexed {} file(s), {} unchanged, {} error(s), {} chunk(s) into {}",
            report.indexed,
            report.unchanged,
            report.errors,
            report.chunks,
            args.db.display()
        ));
    }
    Ok(())
}

fn preview_index(
    args: &SearchIndexArgs,
    ctx: &TbxContext,
    files: &[PathBuf],
    embed_model: &str,
) -> Result<()> {
    let mut total_chunks = 0usize;
    let mut errors = 0usize;

    for file in files {
        match fs::read_to_string(file) {
            Ok(text) => {
                let chunks = chunk_text(&text, args.chunk_size, args.overlap).len();
                total_chunks += chunks;
                emit_index_line(ctx, file, "planned", chunks);
            }
            Err(error) => {
                errors += 1;
                emit_error(ctx, file, &error.to_string());
                if !ctx.continue_on_error {
                    bail!(
                        "failed to read {}; use --continue-on-error to ignore errors",
                        file.display()
                    );
                }
            }
        }
    }

    if !ctx.json {
        ctx.say(&format!(
            "Preview: would index {} file(s) ({} chunk(s)) using {} for {}; no files were written.",
            files.len(),
            total_chunks,
            embed_model,
            args.db.display()
        ));
    }
    let _ = errors;
    Ok(())
}

fn index_files(
    args: &SearchIndexArgs,
    ctx: &TbxContext,
    conn: &Connection,
    client: &AiClient,
    embed_model: &str,
    files: &[PathBuf],
) -> Result<IndexReport> {
    let mut report = IndexReport::default();
    let pb = if files.len() > 1 && !ctx.quiet {
        Some(progress_bar(files.len() as u64))
    } else {
        None
    };

    for file in files {
        if let Some(progress) = &pb {
            progress.set_message(file.display().to_string());
        }
        match index_one(conn, client, embed_model, args, file) {
            Ok(indexed) => {
                if indexed.status == "indexed" {
                    report.indexed += 1;
                    report.chunks += indexed.chunks;
                } else if indexed.status == "unchanged" {
                    report.unchanged += 1;
                }
                emit_index_line(ctx, file, indexed.status, indexed.chunks);
            }
            Err(error) => {
                report.errors += 1;
                emit_error(ctx, file, &error.to_string());
                if !ctx.continue_on_error {
                    if let Some(progress) = &pb {
                        progress.finish_and_clear();
                    }
                    bail!("failed to index {}: {}", file.display(), error);
                }
            }
        }
        if let Some(progress) = &pb {
            progress.inc(1);
        }
    }
    if let Some(progress) = &pb {
        progress.finish_and_clear();
    }
    Ok(report)
}

fn index_one(
    conn: &Connection,
    client: &AiClient,
    embed_model: &str,
    args: &SearchIndexArgs,
    file: &Path,
) -> Result<IndexedFile> {
    let bytes = fs::read(file).with_context(|| format!("read {}", file.display()))?;
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let path_string = file.to_string_lossy().to_string();

    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, hash FROM documents WHERE path = ?1",
            params![&path_string],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((_, existing_hash)) = &existing {
        if existing_hash == &hash {
            return Ok(IndexedFile {
                status: "unchanged",
                chunks: 0,
            });
        }
    }

    let text =
        String::from_utf8(bytes).map_err(|_| anyhow!("{} is not valid UTF-8", file.display()))?;
    let chunks = chunk_text(&text, args.chunk_size, args.overlap);
    if chunks.is_empty() {
        return Ok(IndexedFile {
            status: "skipped",
            chunks: 0,
        });
    }
    let embeddings = embed_chunks(client, embed_model, &chunks)?;
    if embeddings.len() != chunks.len() {
        bail!(
            "embedding provider returned {} vectors for {} chunks",
            embeddings.len(),
            chunks.len()
        );
    }
    for embedding in &embeddings {
        if embedding.is_empty() {
            bail!("embedding provider returned an empty vector");
        }
    }

    let modified = fs::metadata(file)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let indexed_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let size = text.len() as i64;

    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM chunks WHERE document_id IN (SELECT id FROM documents WHERE path = ?1)",
        params![&path_string],
    )?;
    tx.execute(
        "DELETE FROM documents WHERE path = ?1",
        params![&path_string],
    )?;
    tx.execute(
        "INSERT INTO documents (path, hash, size, modified, indexed_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![&path_string, &hash, size, modified, indexed_at],
    )?;
    let document_id = tx.last_insert_rowid();
    for (chunk_index, (chunk, embedding)) in chunks.iter().zip(embeddings.iter()).enumerate() {
        let blob = encode_embedding(embedding);
        tx.execute(
            "INSERT INTO chunks (document_id, chunk_index, text, embedding, dim) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                document_id,
                chunk_index as i64,
                chunk.as_str(),
                blob,
                embedding.len() as i64
            ],
        )?;
    }
    tx.commit()?;

    Ok(IndexedFile {
        status: "indexed",
        chunks: chunks.len(),
    })
}

fn run_query(args: &SearchQueryArgs, ctx: &TbxContext) -> Result<Vec<SearchHit>> {
    let client = args.ai.client()?;
    run_query_with_client(args, ctx, &client)
}

fn run_query_with_client(
    args: &SearchQueryArgs,
    ctx: &TbxContext,
    client: &AiClient,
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

    let conn = open_db(&args.db)?;
    let stored_provider = meta_get(&conn, "provider")?
        .ok_or_else(|| anyhow!("index has no provider metadata; rebuild it"))?;
    let stored_model = meta_get(&conn, "embed_model")?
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

    let query_embeddings = client.embed(&model, std::slice::from_ref(&args.query))?;
    let query_vec = query_embeddings
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("embedding provider returned no query vector"))?;
    if query_vec.is_empty() {
        bail!("embedding provider returned an empty query vector");
    }

    let mut hits = load_hits(&conn, &query_vec)?;
    hits.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    hits.retain(|hit| hit.score >= args.min_score);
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
            ctx.say(&format!(
                "[{}] score={:.4} {} (chunk {})",
                index + 1,
                hit.score,
                hit.path,
                hit.chunk
            ));
            ctx.detail(&format!("    {}", snippet(&hit.text, 240)));
        }
    }

    if args.answer && !hits.is_empty() {
        let answer = answer_query(client, &args.query, &hits)?;
        if ctx.json {
            json_ok(&json!({ "answer": answer }));
        } else {
            ctx.say(&format!("\nAnswer:\n{answer}"));
        }
    }

    Ok(hits)
}

fn load_hits(conn: &Connection, query: &[f32]) -> Result<Vec<SearchHit>> {
    let mut statement = conn.prepare(
        "SELECT d.path, c.chunk_index, c.text, c.embedding, c.dim \
         FROM chunks c JOIN documents d ON d.id = c.document_id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(StoredChunk {
            path: row.get(0)?,
            chunk_index: row.get(1)?,
            text: row.get(2)?,
            embedding: row.get(3)?,
            dim: row.get(4)?,
        })
    })?;

    let mut hits = Vec::new();
    for row in rows {
        let stored = row?;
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
        hits.push(SearchHit {
            path: stored.path,
            chunk: stored.chunk_index,
            score: cosine_similarity(query, &embedding),
            text: stored.text,
        });
    }
    Ok(hits)
}

fn answer_query(client: &AiClient, query: &str, hits: &[SearchHit]) -> Result<String> {
    let mut context = String::new();
    for (index, hit) in hits.iter().enumerate() {
        context.push_str(&format!(
            "\n[{}] {} (chunk {})\n{}\n",
            index + 1,
            hit.path,
            hit.chunk,
            hit.text
        ));
    }
    let prompt = format!(
        "Question: {query}\n\nContext:\n{context}\n\nAnswer using only the context above. Cite sources as [n]."
    );
    let request = ChatRequest::text(prompt).with_system(
        "You are a helpful assistant for local document search. Answer using only the provided context.",
    );
    client.complete(&request)
}

fn open_db(path: &Path) -> Result<Connection> {
    let conn =
        Connection::open(path).with_context(|| format!("open database {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS documents (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             path TEXT NOT NULL UNIQUE,
             hash TEXT NOT NULL,
             size INTEGER NOT NULL,
             modified INTEGER NOT NULL,
             indexed_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS chunks (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             document_id INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
             chunk_index INTEGER NOT NULL,
             text TEXT NOT NULL,
             embedding BLOB NOT NULL,
             dim INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_chunks_document ON chunks(document_id);",
    )
    .with_context(|| format!("initialize database {}", path.display()))?;
    Ok(conn)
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
    Ok(())
}

fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .context("read index metadata")
}

fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn collect_files(
    paths: &[PathBuf],
    recursive: bool,
    ext_filter: Option<&[String]>,
) -> Result<Vec<PathBuf>> {
    let extensions: Vec<String> = match ext_filter {
        Some(list) => list
            .iter()
            .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|ext| !ext.is_empty())
            .collect(),
        None => SUPPORTED_EXTENSIONS
            .iter()
            .map(|ext| (*ext).to_string())
            .collect(),
    };

    let mut files = Vec::new();
    for path in paths {
        if !path.exists() {
            bail!("path not found: {}", path.display());
        }
        if path.is_file() {
            if matches_ext(path, &extensions) {
                files.push(path.clone());
            }
        } else if path.is_dir() {
            if !recursive {
                bail!(
                    "{} is a directory; pass --recursive to index its files",
                    path.display()
                );
            }
            for entry in WalkDir::new(path).min_depth(1) {
                let entry = entry.with_context(|| format!("walk {}", path.display()))?;
                if entry.file_type().is_file() && matches_ext(entry.path(), &extensions) {
                    files.push(entry.path().to_path_buf());
                }
            }
        } else {
            bail!("not a regular file or directory: {}", path.display());
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn matches_ext(path: &Path, extensions: &[String]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extensions.contains(&extension.to_ascii_lowercase()))
        .unwrap_or(false)
}

fn chunk_text(text: &str, chunk_size: usize, overlap: usize) -> Vec<String> {
    if chunk_size == 0 {
        return Vec::new();
    }
    let step = chunk_size.saturating_sub(overlap).max(1);
    let chars: Vec<char> = text.chars().collect();
    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let end = (start + chunk_size).min(chars.len());
        chunks.push(chars[start..end].iter().collect());
        if end == chars.len() {
            break;
        }
        start += step;
    }
    chunks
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

fn hit_json(hit: &SearchHit) -> Value {
    json!({
        "path": hit.path,
        "chunk": hit.chunk,
        "score": hit.score,
        "text": hit.text,
    })
}

fn emit_index_line(ctx: &TbxContext, file: &Path, status: &str, chunks: usize) {
    if ctx.json {
        json_ok(&json!({
            "path": file.to_string_lossy(),
            "chunks": chunks,
            "status": status,
        }));
    } else {
        ctx.detail(&format!(
            "[{}] {} ({} chunk(s))",
            status,
            file.display(),
            chunks
        ));
    }
}

fn emit_error(ctx: &TbxContext, file: &Path, error: &str) {
    if ctx.json {
        json_error(
            &json!({
                "path": file.to_string_lossy(),
                "status": "error",
                "error": error,
            }),
            error,
        );
    } else {
        ctx.say(&format!("error: {}: {error}", file.display()));
    }
}

fn emit_empty(ctx: &TbxContext) {
    if ctx.json {
        json_ok(&json!({ "status": "empty" }));
    } else {
        ctx.say("No text files matched.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            ai: ai_options(),
        }
    }

    fn query_args(db: &Path, query: &str) -> SearchQueryArgs {
        SearchQueryArgs {
            query: query.to_string(),
            db: db.to_path_buf(),
            top_k: 5,
            min_score: 0.5,
            answer: false,
            embed_model: None,
            ai: ai_options(),
        }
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

        let hits = run_query_with_client(&query_args(&db, "rust"), &ctx, &client).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].path.ends_with("rust.md"));
        assert!(hits[0].score > 0.9);

        let hits = run_query_with_client(&query_args(&db, "cooking"), &ctx, &client).unwrap();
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
        }];
        let answer = answer_query(&fake_client(), "where is the key", &hits).unwrap();
        assert_eq!(answer, "fake answer");
    }
}
