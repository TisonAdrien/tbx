//! SQLite schema, migration and write helpers for `tbx search`.
//!
//! Schema v2 keeps the original `documents`/`chunks`/`meta` tables and adds
//! location metadata plus an external-content FTS5 index (`chunks_fts`) that
//! is kept in sync by triggers. Old indexes are migrated in place: missing
//! columns are added, legacy rows are classified as plain text with an old
//! adapter version (so they are refreshed on the next index), and the FTS
//! index is rebuilt from the existing chunks.

use crate::search::adapters::classify_legacy_path;
use anyhow::{bail, Context as _, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

pub(crate) const SCHEMA_VERSION: &str = "2";

/// One document row ready to be written.
#[derive(Debug, Clone)]
pub(crate) struct DocumentRecord {
    pub path: String,
    pub hash: String,
    pub size: i64,
    pub modified: i64,
    pub indexed_at: i64,
    pub kind: String,
    pub source: String,
    pub extension: String,
    pub adapter_version: String,
    pub commit_hash: Option<String>,
    pub revision: Option<String>,
    pub doc_date: Option<i64>,
    pub title: Option<String>,
}

/// One chunk row ready to be written.
#[derive(Debug, Clone)]
pub(crate) struct ChunkWrite {
    pub path: String,
    pub text: String,
    pub embedding: Vec<u8>,
    pub dim: i64,
    pub kind: String,
    pub page: Option<i64>,
    pub line_start: Option<i64>,
    pub line_end: Option<i64>,
    pub offset: Option<i64>,
    pub entry: Option<String>,
    pub table_name: Option<String>,
    pub column_name: Option<String>,
    pub row_id: Option<i64>,
    pub commit_hash: Option<String>,
    pub revision: Option<String>,
    pub location: String,
}

/// Existing document metadata needed to decide whether to skip work.
#[derive(Debug, Clone)]
pub(crate) struct ExistingDocument {
    pub hash: String,
    pub source: String,
    pub kind: String,
    pub extension: String,
    pub adapter_version: String,
    pub commit_hash: Option<String>,
    pub revision: Option<String>,
}

impl ExistingDocument {
    /// Content/metadata fingerprint, ignoring commit information which can be
    /// refreshed without re-extracting a git blob.
    pub(crate) fn matches(&self, document: &DocumentRecord) -> bool {
        self.hash == document.hash
            && self.source == document.source
            && self.kind == document.kind
            && self.extension == document.extension
            && self.adapter_version == document.adapter_version
    }
}

const CREATE_DOCUMENTS: &str = "
CREATE TABLE IF NOT EXISTS documents (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    path TEXT NOT NULL UNIQUE,
    hash TEXT NOT NULL,
    size INTEGER NOT NULL,
    modified INTEGER NOT NULL,
    indexed_at INTEGER NOT NULL,
    kind TEXT,
    source TEXT,
    extension TEXT,
    adapter_version TEXT,
    commit_hash TEXT,
    revision TEXT,
    doc_date INTEGER,
    title TEXT
);";

const CREATE_CHUNKS: &str = "
CREATE TABLE IF NOT EXISTS chunks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    document_id INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL,
    text TEXT NOT NULL,
    embedding BLOB NOT NULL,
    dim INTEGER NOT NULL,
    path TEXT,
    page INTEGER,
    line_start INTEGER,
    line_end INTEGER,
    \"offset\" INTEGER,
    kind TEXT,
    location TEXT,
    entry TEXT,
    table_name TEXT,
    column_name TEXT,
    row_id INTEGER,
    commit_hash TEXT,
    revision TEXT
);";

const DOCUMENT_COLUMNS: &[(&str, &str)] = &[
    ("kind", "TEXT"),
    ("source", "TEXT"),
    ("extension", "TEXT"),
    ("adapter_version", "TEXT"),
    ("commit_hash", "TEXT"),
    ("revision", "TEXT"),
    ("doc_date", "INTEGER"),
    ("title", "TEXT"),
];

const CHUNK_COLUMNS: &[(&str, &str)] = &[
    ("path", "TEXT"),
    ("page", "INTEGER"),
    ("line_start", "INTEGER"),
    ("line_end", "INTEGER"),
    ("offset", "INTEGER"),
    ("kind", "TEXT"),
    ("location", "TEXT"),
    ("entry", "TEXT"),
    ("table_name", "TEXT"),
    ("column_name", "TEXT"),
    ("row_id", "INTEGER"),
    ("commit_hash", "TEXT"),
    ("revision", "TEXT"),
];

const CREATE_TRIGGERS: &str = "
CREATE TRIGGER IF NOT EXISTS chunks_ai AFTER INSERT ON chunks BEGIN
    INSERT INTO chunks_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER IF NOT EXISTS chunks_ad AFTER DELETE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER IF NOT EXISTS chunks_au AFTER UPDATE OF text ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO chunks_fts(rowid, text) VALUES (new.id, new.text);
END;
";

const CREATE_INDEXES: &str = "
CREATE INDEX IF NOT EXISTS idx_chunks_document ON chunks(document_id);
CREATE INDEX IF NOT EXISTS idx_chunks_path ON chunks(path);
CREATE INDEX IF NOT EXISTS idx_chunks_kind ON chunks(kind);
CREATE INDEX IF NOT EXISTS idx_documents_source ON documents(source);
CREATE INDEX IF NOT EXISTS idx_documents_kind ON documents(kind);
";

/// Open (or create) a search database and migrate it to the current schema.
pub(crate) fn open_db(path: &Path) -> Result<Connection> {
    let conn =
        Connection::open(path).with_context(|| format!("open database {}", path.display()))?;
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")
        .with_context(|| format!("initialize database {}", path.display()))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );",
    )
    .with_context(|| format!("initialize database {}", path.display()))?;

    // Capture pre-migration state before creating the new objects.
    let previous_version = meta_get(&conn, "schema_version")?;
    let had_fts = object_exists(&conn, "table", "chunks_fts")?;
    let had_triggers = trigger_count(&conn)? == 3;

    conn.execute_batch(&format!("{CREATE_DOCUMENTS}\n{CREATE_CHUNKS}"))
        .with_context(|| format!("initialize database tables {}", path.display()))?;

    let documents_added = add_missing_columns(&conn, "documents", DOCUMENT_COLUMNS)?;
    let chunks_added = add_missing_columns(&conn, "chunks", CHUNK_COLUMNS)?;
    let columns_added = documents_added + chunks_added > 0;
    let legacy = previous_version.as_deref() != Some(SCHEMA_VERSION) || columns_added;

    if legacy {
        backfill_legacy(&conn)?;
    }

    if let Err(error) = conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
             text,
             content='chunks',
             content_rowid='id',
             tokenize='unicode61 remove_diacritics 2'
         );",
    ) {
        bail!(
            "SQLite FTS5 is required for `tbx search` but is unavailable in this build ({error})"
        );
    }
    conn.execute_batch(CREATE_TRIGGERS)?;
    if !had_fts || !had_triggers || legacy {
        conn.execute_batch("INSERT INTO chunks_fts(chunks_fts) VALUES('rebuild');")
            .with_context(|| format!("rebuild FTS5 index in {}", path.display()))?;
    }
    conn.execute_batch(CREATE_INDEXES)?;

    if meta_get(&conn, "embed_dim")?.is_none() {
        let dim: Option<i64> = conn
            .query_row(
                "SELECT dim FROM chunks WHERE dim > 0 ORDER BY id LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        meta_set(&conn, "embed_dim", &dim.unwrap_or(0).to_string())?;
    }
    meta_set(&conn, "schema_version", SCHEMA_VERSION)?;
    Ok(conn)
}

fn object_exists(conn: &Connection, object_type: &str, name: &str) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = ?1 AND name = ?2",
        params![object_type, name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn trigger_count(conn: &Connection) -> Result<i64> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name IN ('chunks_ai', 'chunks_ad', 'chunks_au')",
        [],
        |row| row.get(0),
    )?;
    Ok(count)
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>> {
    let pragma = format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\""));
    let mut statement = conn.prepare(&pragma)?;
    let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
    let mut names = HashSet::new();
    for row in rows {
        names.insert(row?);
    }
    Ok(names)
}

fn add_missing_columns(conn: &Connection, table: &str, columns: &[(&str, &str)]) -> Result<usize> {
    let existing = table_columns(conn, table)?;
    let mut added = 0;
    for (name, declared) in columns {
        if existing.contains(*name) {
            continue;
        }
        let sql = format!(
            "ALTER TABLE \"{}\" ADD COLUMN \"{}\" {}",
            table.replace('"', "\"\""),
            name.replace('"', "\"\""),
            declared
        );
        conn.execute_batch(&sql)
            .with_context(|| format!("migrate table {table}: add column {name}"))?;
        added += 1;
    }
    Ok(added)
}

fn backfill_legacy(conn: &Connection) -> Result<()> {
    // Old documents were all plain text; classify them so filters work and
    // mark adapter_version="1" so the next index refreshes their chunks with
    // locations. (Current adapter version is "2".)
    let mut statement = conn.prepare(
        "SELECT id, path, source, kind, extension, adapter_version FROM documents \
         WHERE source IS NULL OR source = '' OR kind IS NULL OR kind = '' \
            OR extension IS NULL OR extension = '' OR adapter_version IS NULL \
            OR adapter_version = ''",
    )?;
    type LegacyDocumentRow = (
        i64,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<LegacyDocumentRow> = statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);

    for (id, path, source, kind, extension, adapter_version) in rows {
        let (classified_kind, classified_ext) = classify_legacy_path(&path);
        let source = source
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "text".to_string());
        let kind = kind
            .filter(|value| !value.is_empty())
            .unwrap_or(classified_kind);
        let extension = extension
            .filter(|value| !value.is_empty())
            .unwrap_or(classified_ext);
        let version = adapter_version
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "1".to_string());
        conn.execute(
            "UPDATE documents SET source = ?1, kind = ?2, extension = ?3, adapter_version = ?4 WHERE id = ?5",
            params![source, kind, extension, version, id],
        )?;
    }

    // Chunks inherit path/kind/location from their document. For schema v1
    // chunks location starts as the bare path (no line/page information was
    // recorded then).
    conn.execute_batch(
        "UPDATE chunks SET path = (SELECT d.path FROM documents d WHERE d.id = chunks.document_id)
             WHERE path IS NULL OR path = '';
         UPDATE chunks SET kind = (SELECT d.kind FROM documents d WHERE d.id = chunks.document_id)
             WHERE kind IS NULL OR kind = '';
         UPDATE chunks SET location = COALESCE(NULLIF(path, ''), (SELECT d.path FROM documents d WHERE d.id = chunks.document_id))
             WHERE location IS NULL OR location = '';",
    )
    .context("backfill chunk location metadata")?;
    Ok(())
}

pub(crate) fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .context("read index metadata")
}

pub(crate) fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub(crate) fn lookup_document(conn: &Connection, path: &str) -> Result<Option<ExistingDocument>> {
    conn.query_row(
        "SELECT hash, COALESCE(source, ''), COALESCE(kind, ''), \
                COALESCE(extension, ''), COALESCE(adapter_version, ''), \
                commit_hash, revision \
         FROM documents WHERE path = ?1",
        params![path],
        |row| {
            Ok(ExistingDocument {
                hash: row.get(0)?,
                source: row.get(1)?,
                kind: row.get(2)?,
                extension: row.get(3)?,
                adapter_version: row.get(4)?,
                commit_hash: row.get(5)?,
                revision: row.get(6)?,
            })
        },
    )
    .optional()
    .context("look up indexed document")
}

pub(crate) fn replace_document(
    conn: &Connection,
    document: &DocumentRecord,
    chunks: &[ChunkWrite],
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM chunks WHERE document_id IN (SELECT id FROM documents WHERE path = ?1)",
        params![&document.path],
    )?;
    tx.execute(
        "DELETE FROM documents WHERE path = ?1",
        params![&document.path],
    )?;
    tx.execute(
        "INSERT INTO documents
             (path, hash, size, modified, indexed_at, kind, source, extension, adapter_version, commit_hash, revision, doc_date, title)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            &document.path,
            &document.hash,
            document.size,
            document.modified,
            document.indexed_at,
            &document.kind,
            &document.source,
            &document.extension,
            &document.adapter_version,
            &document.commit_hash,
            &document.revision,
            document.doc_date,
            &document.title,
        ],
    )?;
    let document_id = tx.last_insert_rowid();
    {
        let mut insert = tx.prepare(
            "INSERT INTO chunks
                 (document_id, path, chunk_index, text, embedding, dim, kind, page, line_start, line_end, \"offset\", entry, table_name, column_name, row_id, commit_hash, revision, location)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        )?;
        for (chunk_index, chunk) in chunks.iter().enumerate() {
            insert.execute(params![
                document_id,
                &chunk.path,
                chunk_index as i64,
                &chunk.text,
                &chunk.embedding,
                chunk.dim,
                &chunk.kind,
                chunk.page,
                chunk.line_start,
                chunk.line_end,
                chunk.offset,
                &chunk.entry,
                &chunk.table_name,
                &chunk.column_name,
                chunk.row_id,
                &chunk.commit_hash,
                &chunk.revision,
                &chunk.location,
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Refresh commit metadata without re-extracting/re-embedding unchanged git
/// content. Used when the same tree is indexed again at another revision.
pub(crate) fn update_git_metadata(
    conn: &Connection,
    path: &str,
    commit_hash: &str,
    revision: &str,
    modified: i64,
    indexed_at: i64,
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE documents SET commit_hash = ?1, revision = ?2, modified = ?3, indexed_at = ?4 \
         WHERE path = ?5 AND source = 'git'",
        params![commit_hash, revision, modified, indexed_at, path],
    )?;
    tx.execute(
        "UPDATE chunks SET commit_hash = ?1, revision = ?2 \
         WHERE document_id IN (SELECT id FROM documents WHERE path = ?3 AND source = 'git')",
        params![commit_hash, revision, path],
    )?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn delete_document_if_source(
    conn: &Connection,
    path: &str,
    source: &str,
) -> Result<bool> {
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, COALESCE(source, '') FROM documents WHERE path = ?1",
            params![path],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((id, existing_source)) = existing else {
        return Ok(false);
    };
    if existing_source != source {
        return Ok(false);
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM chunks WHERE document_id = ?1", params![id])?;
    tx.execute("DELETE FROM documents WHERE id = ?1", params![id])?;
    tx.commit()?;
    Ok(true)
}

pub(crate) fn list_document_paths_by_source(
    conn: &Connection,
    source: &str,
) -> Result<Vec<String>> {
    let mut statement =
        conn.prepare("SELECT path FROM documents WHERE source = ?1 ORDER BY path")?;
    let rows = statement.query_map(params![source], |row| row.get::<_, String>(0))?;
    let mut paths = Vec::new();
    for row in rows {
        paths.push(row?);
    }
    Ok(paths)
}

pub(crate) fn has_embeddings(conn: &Connection) -> Result<bool> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM chunks WHERE dim > 0", [], |row| {
        row.get(0)
    })?;
    Ok(count > 0)
}

pub(crate) fn count_chunks_without_embeddings(conn: &Connection) -> Result<i64> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM chunks WHERE dim <= 0", [], |row| {
        row.get(0)
    })?;
    Ok(count)
}

/// Enforce a single embedding dimension across the index and record it in
/// `meta.embed_dim`. An index previously built without embeddings (dim 0) is
/// upgraded on the first embedded chunk.
pub(crate) fn record_embed_dim(conn: &Connection, dim: i64) -> Result<()> {
    if dim <= 0 {
        return Ok(());
    }
    let stored = meta_get(conn, "embed_dim")?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    if stored == 0 {
        meta_set(conn, "embed_dim", &dim.to_string())?;
    } else if stored != dim {
        bail!(
            "embedding dimension mismatch: index stores {stored}-dimensional vectors, but the provider returned {dim}; use the same embedding model or rebuild the index"
        );
    }
    Ok(())
}

pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn file_mtime(path: &Path) -> i64 {
    fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "tbx-search-db-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        directory.join("test.db")
    }

    #[test]
    fn migrates_legacy_database_and_rebuilds_fts() {
        let path = temp_db("legacy");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE documents (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     path TEXT NOT NULL UNIQUE,
                     hash TEXT NOT NULL,
                     size INTEGER NOT NULL,
                     modified INTEGER NOT NULL,
                     indexed_at INTEGER NOT NULL
                 );
                 CREATE TABLE chunks (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     document_id INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                     chunk_index INTEGER NOT NULL,
                     text TEXT NOT NULL,
                     embedding BLOB NOT NULL,
                     dim INTEGER NOT NULL
                 );
                 INSERT INTO meta (key, value) VALUES ('provider', 'ollama'), ('embed_model', 'm');
                 INSERT INTO documents (path, hash, size, modified, indexed_at)
                     VALUES ('notes.md', 'abc', 10, 1, 2);
                 INSERT INTO chunks (document_id, chunk_index, text, embedding, dim)
                     VALUES (1, 0, 'legacy rust ownership text', X'0000803F', 1);
                 INSERT INTO chunks (document_id, chunk_index, text, embedding, dim)
                     VALUES (1, 1, 'second chunk', X'0000803F', 1);",
            )
            .unwrap();
        }
        let conn = open_db(&path).unwrap();
        assert_eq!(
            meta_get(&conn, "schema_version").unwrap().as_deref(),
            Some("2")
        );
        assert_eq!(meta_get(&conn, "embed_dim").unwrap().as_deref(), Some("1"));
        let (source, kind, extension, adapter_version, location): (
            String,
            String,
            String,
            String,
            String,
        ) = conn
            .query_row(
                "SELECT d.source, d.kind, d.extension, d.adapter_version, c.location
                 FROM documents d JOIN chunks c ON c.document_id = d.id ORDER BY c.chunk_index LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .unwrap();
        assert_eq!(source, "text");
        assert_eq!(kind, "text");
        assert_eq!(extension, "md");
        assert_eq!(adapter_version, "1");
        assert_eq!(location, "notes.md");
        let hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH '\"rust\"'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);
        // Reopening an up-to-date database must be a no-op.
        drop(conn);
        let conn = open_db(&path).unwrap();
        let chunks: i64 = conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(chunks, 2);
    }

    #[test]
    fn replacing_document_updates_fts_and_removes_old_chunks() {
        let path = temp_db("replace");
        let conn = open_db(&path).unwrap();
        let make_document = |hash: &str| DocumentRecord {
            path: "doc.txt".to_string(),
            hash: hash.to_string(),
            size: 3,
            modified: 1,
            indexed_at: 2,
            kind: "text".to_string(),
            source: "text".to_string(),
            extension: "txt".to_string(),
            adapter_version: "2".to_string(),
            commit_hash: None,
            revision: None,
            doc_date: None,
            title: None,
        };
        let chunk = |text: &str| ChunkWrite {
            path: "doc.txt".to_string(),
            text: text.to_string(),
            embedding: Vec::new(),
            dim: 0,
            kind: "text".to_string(),
            page: None,
            line_start: Some(1),
            line_end: Some(1),
            offset: Some(0),
            entry: None,
            table_name: None,
            column_name: None,
            row_id: None,
            commit_hash: None,
            revision: None,
            location: "doc.txt#L1".to_string(),
        };
        replace_document(
            &conn,
            &make_document("h1"),
            &[chunk("alpha banana"), chunk("beta")],
        )
        .unwrap();
        let count = |term: &str| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH ?1",
                params![format!("\"{term}\"")],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(count("banana"), 1);
        replace_document(&conn, &make_document("h2"), &[chunk("gamma")]).unwrap();
        assert_eq!(count("banana"), 0);
        assert_eq!(count("gamma"), 1);
        let chunks: i64 = conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(chunks, 1);
    }
}
