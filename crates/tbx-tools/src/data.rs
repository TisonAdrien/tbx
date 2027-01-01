//! `tbx data` — query, diff, and validate tabular data.
//!
//! Supported inputs are CSV, TSV, JSON (array of objects or a single object),
//! and JSON Lines (one object per line). Data is loaded into an in-memory
//! SQLite database for `query`; identifiers and SQL statements are checked so
//! that only read-only SELECT/WITH queries can run.
//!
//! `validate` implements a deterministic JSON Schema subset (no network, no
//! remote `$ref`) and reports unsupported keywords as warnings.

use anyhow::{anyhow, bail, Context as _, Result};
use base64::Engine as _;
use clap::{Args, Subcommand, ValueEnum};
use regex::Regex;
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tbx_core::json::emit_json;
use tbx_core::{json_ok, Context, Tool};

use crate::util::{percent_decode, read_stdin_string, strip_bom};

// ---------------------------------------------------------------------------
// CLI types
// ---------------------------------------------------------------------------

/// Subcommands of `tbx data`.
#[derive(Subcommand, Debug, Clone)]
pub enum DataCmd {
    /// Run a read-only SQL query against a data file (in-memory SQLite)
    Query(DataQueryArgs),
    /// Compare two data files by key (or by row position without a key)
    Diff(DataDiffArgs),
    /// Validate rows against a JSON Schema subset
    Validate(DataValidateArgs),
}

/// Arguments for `tbx data query`.
#[derive(Args, Debug, Clone)]
pub struct DataQueryArgs {
    /// Input file (CSV, TSV, JSON, JSONL); use `-` to read from stdin
    pub input: PathBuf,

    /// Single read-only SELECT/WITH query. The table is available as `data` and as the sanitized file stem.
    pub sql: String,

    /// Output format (the global --json flag emits one JSONL envelope instead)
    #[arg(long, value_enum, ignore_case = true, default_value_t = QueryFormat::Json)]
    pub format: QueryFormat,

    /// Maximum rows to return (0 = unlimited); truncation is reported as a warning
    #[arg(long, value_name = "N", default_value_t = 100_000)]
    pub max_rows: usize,

    /// Query time limit in milliseconds (0 = no limit)
    #[arg(long, value_name = "MS", default_value_t = 30_000)]
    pub timeout_ms: u64,
}

/// Output formats for `tbx data query`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryFormat {
    /// JSON array of objects
    Json,
    /// JSON Lines, one object per row
    Jsonl,
    /// Comma-separated values with a header row
    Csv,
    /// Aligned human-readable table
    Table,
}

impl QueryFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Jsonl => "jsonl",
            Self::Csv => "csv",
            Self::Table => "table",
        }
    }
}

impl std::fmt::Display for QueryFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Output formats for `tbx data diff`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffFormat {
    /// Full JSON report with added/removed/changed rows
    Json,
    /// Summary counts as CSV
    Csv,
    /// Summary counts as an aligned table
    Table,
}

impl DiffFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Csv => "csv",
            Self::Table => "table",
        }
    }
}

impl std::fmt::Display for DiffFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Arguments for `tbx data diff`.
#[derive(Args, Debug, Clone)]
pub struct DataDiffArgs {
    /// Old data file (CSV, TSV, JSON, JSONL; `-` for stdin)
    pub old: PathBuf,

    /// New data file (CSV, TSV, JSON, JSONL; `-` for stdin)
    pub new: PathBuf,

    /// Key column(s), comma-separated for a composite key (e.g. `id` or `region,id`).
    /// Without --key, rows are compared positionally by row index.
    #[arg(long, value_name = "COLUMNS")]
    pub key: Option<String>,

    /// Output format (csv/table print summary counts only; json has row-level details)
    #[arg(long, value_enum, ignore_case = true, default_value_t = DiffFormat::Json)]
    pub format: DiffFormat,
}

/// Arguments for `tbx data validate`.
#[derive(Args, Debug, Clone)]
pub struct DataValidateArgs {
    /// Input file (JSON, JSONL, CSV, TSV); use `-` to read from stdin
    pub input: PathBuf,

    /// JSON Schema file (deterministic subset; local $ref only)
    #[arg(long, value_name = "FILE")]
    pub schema: PathBuf,
}

/// `tbx data` tool implementation.
#[derive(Debug, Clone)]
pub struct DataTool {
    pub cmd: DataCmd,
}

impl Tool for DataTool {
    fn name(&self) -> &'static str {
        "data"
    }

    fn description(&self) -> &'static str {
        "Query, diff, and validate CSV, TSV, JSON, and JSONL data"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        match &self.cmd {
            DataCmd::Query(args) => run_query_command(args, ctx),
            DataCmd::Diff(args) => run_diff_command(args, ctx),
            DataCmd::Validate(args) => run_validate_command(args, ctx),
        }
    }
}

// ---------------------------------------------------------------------------
// Loading data files
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceFormat {
    Csv,
    Tsv,
    Json,
    Jsonl,
}

impl SourceFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Json => "json",
            Self::Jsonl => "jsonl",
        }
    }
}

/// A parsed dataset whose rows are JSON objects. CSV/TSV cells are strings
/// (including empty strings); JSON values keep their original types.
#[derive(Debug, Clone)]
struct Dataset {
    format: SourceFormat,
    /// Column order: CSV header order, or the sorted union of JSON keys.
    columns: Vec<String>,
    records: Vec<Map<String, Value>>,
    warnings: Vec<String>,
}

fn read_input_text(path: &Path) -> Result<(String, String)> {
    if path == Path::new("-") {
        Ok(("-".to_string(), read_stdin_string()?))
    } else {
        let label = path.display().to_string();
        let text = fs::read_to_string(path).with_context(|| format!("failed to read {label}"))?;
        Ok((label, text))
    }
}

fn sniff_format(text: &str) -> SourceFormat {
    let text = strip_bom(text);
    let trimmed = text.trim_start();
    if trimmed.starts_with('[') {
        return SourceFormat::Json;
    }
    if trimmed.starts_with('{') {
        if serde_json::from_str::<Value>(trimmed).is_ok() {
            return SourceFormat::Json;
        }
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        if !lines.is_empty()
            && lines
                .iter()
                .all(|line| serde_json::from_str::<Value>(line).is_ok())
        {
            return SourceFormat::Jsonl;
        }
        return SourceFormat::Json;
    }
    let first = trimmed.lines().next().unwrap_or("");
    if first.contains('\t') {
        SourceFormat::Tsv
    } else {
        SourceFormat::Csv
    }
}

fn detect_source_format(path: &Path, text: &str) -> SourceFormat {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    match extension.as_deref() {
        Some("csv") => SourceFormat::Csv,
        Some("tsv") | Some("tab") => SourceFormat::Tsv,
        Some("json") => SourceFormat::Json,
        Some("jsonl") | Some("ndjson") => SourceFormat::Jsonl,
        _ => sniff_format(text),
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Trim, fill empties, and deduplicate CSV header names.
fn dedupe_csv_headers(raw: &[String]) -> Vec<String> {
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut columns = Vec::with_capacity(raw.len());
    for (index, name) in raw.iter().enumerate() {
        let trimmed = name.trim();
        let base = if trimmed.is_empty() {
            format!("column_{}", index + 1)
        } else {
            trimmed.to_string()
        };
        let mut candidate = base.clone();
        let mut suffix = 1usize;
        while used.contains(&candidate) {
            suffix += 1;
            candidate = format!("{base}_{suffix}");
        }
        used.insert(candidate.clone());
        columns.push(candidate);
    }
    columns
}

fn dedupe_output_columns(raw: &[String]) -> Vec<String> {
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut columns = Vec::with_capacity(raw.len());
    for (index, name) in raw.iter().enumerate() {
        let base = if name.is_empty() {
            format!("column_{}", index + 1)
        } else {
            name.clone()
        };
        let mut candidate = base.clone();
        let mut suffix = 1usize;
        while used.contains(&candidate) {
            suffix += 1;
            candidate = format!("{base}_{suffix}");
        }
        used.insert(candidate.clone());
        columns.push(candidate);
    }
    columns
}

fn csv_dataset(text: &str, delimiter: u8) -> Result<Dataset> {
    let format = if delimiter == b'\t' {
        SourceFormat::Tsv
    } else {
        SourceFormat::Csv
    };
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(true)
        .flexible(false)
        .from_reader(text.as_bytes());
    let headers = reader.headers().context("read CSV/TSV header row")?.clone();
    if headers.is_empty() {
        bail!("empty input: a header row is required");
    }
    let raw: Vec<String> = headers.iter().map(|header| header.to_string()).collect();
    let columns = dedupe_csv_headers(&raw);
    let mut records = Vec::new();
    for (record_index, record) in reader.records().enumerate() {
        let record =
            record.with_context(|| format!("parse CSV/TSV record {}", record_index + 1))?;
        let mut object = Map::new();
        for (index, column) in columns.iter().enumerate() {
            let cell = record.get(index).unwrap_or("");
            object.insert(column.clone(), Value::String(cell.to_string()));
        }
        records.push(object);
    }
    Ok(Dataset {
        format,
        columns,
        records,
        warnings: Vec::new(),
    })
}

fn parse_json_objects(text: &str) -> Result<Dataset> {
    let value: Value = serde_json::from_str(text).context("parse JSON input")?;
    let mut records = Vec::new();
    let mut keys: BTreeSet<String> = BTreeSet::new();
    match value {
        Value::Array(items) => {
            for (index, item) in items.into_iter().enumerate() {
                let object = match item {
                    Value::Object(object) => object,
                    other => bail!(
                        "JSON record {index} is not an object (got {})",
                        json_type_name(&other)
                    ),
                };
                for key in object.keys() {
                    if key.is_empty() {
                        bail!(
                            "JSON record {index} has an empty property name, which is not supported as a SQL column"
                        );
                    }
                    keys.insert(key.clone());
                }
                records.push(object);
            }
        }
        Value::Object(object) => {
            for key in object.keys() {
                if key.is_empty() {
                    bail!(
                        "JSON record 0 has an empty property name, which is not supported as a SQL column"
                    );
                }
                keys.insert(key.clone());
            }
            records.push(object);
        }
        other => bail!(
            "JSON input must be an array of objects or an object (got {})",
            json_type_name(&other)
        ),
    }
    Ok(Dataset {
        format: SourceFormat::Json,
        columns: keys.into_iter().collect(),
        records,
        warnings: Vec::new(),
    })
}

fn parse_jsonl_objects(text: &str) -> Result<Dataset> {
    let mut records = Vec::new();
    let mut keys: BTreeSet<String> = BTreeSet::new();
    for (line_index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .with_context(|| format!("parse JSONL line {}", line_index + 1))?;
        let object = match value {
            Value::Object(object) => object,
            other => bail!(
                "JSONL line {} is not an object (got {})",
                line_index + 1,
                json_type_name(&other)
            ),
        };
        for key in object.keys() {
            if key.is_empty() {
                bail!(
                    "JSONL line {} has an empty property name, which is not supported as a SQL column",
                    line_index + 1
                );
            }
            keys.insert(key.clone());
        }
        records.push(object);
    }
    Ok(Dataset {
        format: SourceFormat::Jsonl,
        columns: keys.into_iter().collect(),
        records,
        warnings: Vec::new(),
    })
}

/// Load a dataset (objects only) from text in the given format. A `.json`
/// file that actually contains JSON Lines is accepted with a warning.
fn load_dataset(text: &str, format: SourceFormat) -> Result<Dataset> {
    let text = strip_bom(text);
    match format {
        SourceFormat::Csv => csv_dataset(text, b','),
        SourceFormat::Tsv => csv_dataset(text, b'\t'),
        SourceFormat::Json => match parse_json_objects(text) {
            Ok(dataset) => Ok(dataset),
            Err(json_error) => match parse_jsonl_objects(text) {
                Ok(mut dataset) if !dataset.records.is_empty() => {
                    dataset.format = SourceFormat::Json;
                    dataset.warnings.push(
                        "input has a .json name but contains JSON Lines; parsed as JSONL"
                            .to_string(),
                    );
                    Ok(dataset)
                }
                _ => Err(json_error),
            },
        },
        SourceFormat::Jsonl => {
            let mut dataset = parse_jsonl_objects(text)?;
            dataset.format = SourceFormat::Jsonl;
            Ok(dataset)
        }
    }
}

fn parse_json_records_any(text: &str) -> Result<Vec<Value>> {
    let value: Value = serde_json::from_str(text).context("parse JSON input")?;
    Ok(match value {
        Value::Array(items) => items,
        other => vec![other],
    })
}

fn parse_jsonl_records_any(text: &str) -> Result<Vec<Value>> {
    let mut records = Vec::new();
    for (line_index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .with_context(|| format!("parse JSONL line {}", line_index + 1))?;
        records.push(value);
    }
    Ok(records)
}

/// Records for `validate`: JSON arrays may contain any JSON values; CSV/TSV
/// rows become objects with string cells.
fn load_validation_records(
    text: &str,
    path: &Path,
) -> Result<(Vec<Value>, SourceFormat, Vec<String>)> {
    let text = strip_bom(text);
    let format = detect_source_format(path, text);
    match format {
        SourceFormat::Csv | SourceFormat::Tsv => {
            let dataset = load_dataset(text, format)?;
            let records: Vec<Value> = dataset
                .records
                .iter()
                .map(|record| Value::Object(record.clone()))
                .collect();
            let mut warnings = dataset.warnings;
            warnings.push(
                "CSV/TSV cells are validated as strings; no type coercion is applied".to_string(),
            );
            Ok((records, format, warnings))
        }
        SourceFormat::Json => match parse_json_records_any(text) {
            Ok(records) => Ok((records, format, Vec::new())),
            Err(json_error) => match parse_jsonl_records_any(text) {
                Ok(records) if !records.is_empty() => Ok((
                    records,
                    SourceFormat::Json,
                    vec![
                        "input has a .json name but contains JSON Lines; parsed as JSONL"
                            .to_string(),
                    ],
                )),
                _ => Err(json_error),
            },
        },
        SourceFormat::Jsonl => Ok((parse_jsonl_records_any(text)?, format, Vec::new())),
    }
}

// ---------------------------------------------------------------------------
// SQLite loading and querying
// ---------------------------------------------------------------------------

const SQLITE_KEYWORDS: &[&str] = &[
    "abort",
    "action",
    "add",
    "after",
    "all",
    "alter",
    "analyze",
    "and",
    "as",
    "asc",
    "attach",
    "autoincrement",
    "before",
    "begin",
    "between",
    "by",
    "cascade",
    "case",
    "cast",
    "check",
    "collate",
    "column",
    "commit",
    "conflict",
    "constraint",
    "create",
    "cross",
    "current",
    "current_date",
    "current_time",
    "current_timestamp",
    "database",
    "default",
    "deferrable",
    "deferred",
    "delete",
    "desc",
    "detach",
    "distinct",
    "drop",
    "each",
    "else",
    "end",
    "escape",
    "except",
    "exclusive",
    "exists",
    "explain",
    "fail",
    "for",
    "foreign",
    "from",
    "full",
    "glob",
    "group",
    "having",
    "if",
    "ignore",
    "immediate",
    "in",
    "index",
    "indexed",
    "initially",
    "inner",
    "insert",
    "instead",
    "intersect",
    "into",
    "is",
    "isnull",
    "join",
    "key",
    "left",
    "like",
    "limit",
    "match",
    "natural",
    "no",
    "not",
    "notnull",
    "null",
    "of",
    "offset",
    "on",
    "or",
    "order",
    "outer",
    "plan",
    "pragma",
    "primary",
    "query",
    "raise",
    "recursive",
    "references",
    "regexp",
    "reindex",
    "release",
    "rename",
    "replace",
    "restrict",
    "right",
    "rollback",
    "row",
    "savepoint",
    "select",
    "set",
    "table",
    "temp",
    "temporary",
    "then",
    "to",
    "transaction",
    "trigger",
    "union",
    "unique",
    "update",
    "using",
    "vacuum",
    "values",
    "view",
    "virtual",
    "when",
    "where",
    "with",
    "without",
];

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Turn a file stem into a safe, SQL-friendly table name. `data` is reserved
/// as the always-available alias.
fn sanitize_table_name(path: &Path) -> String {
    let stem = if path == Path::new("-") {
        "data".to_string()
    } else {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_else(|| "data".to_string())
    };
    let mut name: String = stem
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    while name.starts_with('_') {
        name.remove(0);
    }
    if name.is_empty() || name.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        name = format!("t_{name}");
    }
    let lower = name.to_ascii_lowercase();
    if SQLITE_KEYWORDS.contains(&lower.as_str()) || lower.starts_with("sqlite_") {
        name = format!("t_{name}");
    }
    if name.eq_ignore_ascii_case("data") {
        "data".to_string()
    } else {
        name
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColumnKind {
    Integer,
    Real,
    Boolean,
    Text,
}

impl ColumnKind {
    fn sql_type(self) -> &'static str {
        match self {
            Self::Integer | Self::Boolean => "INTEGER",
            Self::Real => "REAL",
            Self::Text => "TEXT",
        }
    }
}

#[derive(Default)]
struct TypeFlags {
    integer: bool,
    real: bool,
    boolean: bool,
    text: bool,
}

fn json_number_kind(number: &serde_json::Number) -> (bool, bool) {
    if number.is_i64() {
        (true, false)
    } else if let Some(unsigned) = number.as_u64() {
        if unsigned <= i64::MAX as u64 {
            (true, false)
        } else {
            (false, true)
        }
    } else {
        (false, true)
    }
}

/// Infer SQLite column kinds. CSV cells are parsed as numbers when every
/// non-empty cell of the column is numeric; JSON keeps native types and
/// stringifies nested objects/arrays.
fn infer_column_kinds(dataset: &Dataset) -> Vec<ColumnKind> {
    let csv_source = matches!(dataset.format, SourceFormat::Csv | SourceFormat::Tsv);
    dataset
        .columns
        .iter()
        .map(|column| {
            let mut flags = TypeFlags::default();
            for record in &dataset.records {
                let Some(value) = record.get(column) else {
                    continue;
                };
                match value {
                    Value::Null => {}
                    Value::String(text) => {
                        if csv_source {
                            if text.is_empty() {
                                continue;
                            }
                            if text.parse::<i64>().is_ok() {
                                flags.integer = true;
                            } else if text
                                .parse::<f64>()
                                .ok()
                                .is_some_and(|number| number.is_finite())
                            {
                                flags.real = true;
                            } else {
                                flags.text = true;
                            }
                        } else {
                            flags.text = true;
                        }
                    }
                    Value::Number(number) => {
                        let (integer, real) = json_number_kind(number);
                        flags.integer |= integer;
                        flags.real |= real;
                    }
                    Value::Bool(_) => flags.boolean = true,
                    Value::Array(_) | Value::Object(_) => flags.text = true,
                }
            }
            if flags.text || (flags.boolean && (flags.integer || flags.real)) {
                ColumnKind::Text
            } else if flags.boolean {
                ColumnKind::Boolean
            } else if flags.real || (flags.integer && false) {
                ColumnKind::Real
            } else if flags.integer {
                ColumnKind::Integer
            } else {
                ColumnKind::Text
            }
        })
        .collect()
}

fn json_scalar_to_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

fn to_sql_value(value: &Value, kind: ColumnKind, csv_source: bool) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::String(text) if csv_source => {
            if text.is_empty() {
                SqlValue::Null
            } else {
                match kind {
                    ColumnKind::Integer => text
                        .parse::<i64>()
                        .map(SqlValue::Integer)
                        .unwrap_or_else(|_| SqlValue::Text(text.clone())),
                    ColumnKind::Real => text
                        .parse::<f64>()
                        .map(SqlValue::Real)
                        .unwrap_or_else(|_| SqlValue::Text(text.clone())),
                    _ => SqlValue::Text(text.clone()),
                }
            }
        }
        Value::String(text) => SqlValue::Text(text.clone()),
        Value::Number(number) => match kind {
            ColumnKind::Integer => number
                .as_i64()
                .map(SqlValue::Integer)
                .unwrap_or_else(|| SqlValue::Real(number.as_f64().unwrap_or(0.0))),
            ColumnKind::Real => SqlValue::Real(number.as_f64().unwrap_or(0.0)),
            _ => SqlValue::Text(json_scalar_to_text(value)),
        },
        Value::Bool(flag) => match kind {
            ColumnKind::Boolean => SqlValue::Integer(if *flag { 1 } else { 0 }),
            _ => SqlValue::Text(if *flag { "true" } else { "false" }.to_string()),
        },
        Value::Array(_) | Value::Object(_) => SqlValue::Text(value.to_string()),
    }
}

fn load_into_sqlite(dataset: &Dataset, table: &str, conn: &Connection) -> Result<()> {
    let csv_source = matches!(dataset.format, SourceFormat::Csv | SourceFormat::Tsv);
    let kinds = infer_column_kinds(dataset);
    let column_defs: Vec<String> = dataset
        .columns
        .iter()
        .zip(kinds.iter())
        .map(|(column, kind)| format!("{} {}", quote_ident(column), kind.sql_type()))
        .collect();
    let create = format!(
        "CREATE TABLE {} ({})",
        quote_ident(table),
        column_defs.join(", ")
    );
    conn.execute_batch(&create)
        .with_context(|| format!("create in-memory table '{table}'"))?;

    let column_list = dataset
        .columns
        .iter()
        .map(|column| quote_ident(column))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = std::iter::repeat_n("?", dataset.columns.len())
        .collect::<Vec<_>>()
        .join(", ");
    let insert = format!(
        "INSERT INTO {} ({column_list}) VALUES ({placeholders})",
        quote_ident(table)
    );

    conn.execute_batch("BEGIN")
        .context("begin in-memory import")?;
    let import_result = (|| -> Result<()> {
        let mut statement = conn
            .prepare(&insert)
            .with_context(|| format!("prepare insert into '{table}'"))?;
        for record in &dataset.records {
            let params: Vec<SqlValue> = dataset
                .columns
                .iter()
                .zip(kinds.iter())
                .map(|(column, kind)| {
                    let value = record.get(column).unwrap_or(&Value::Null);
                    to_sql_value(value, *kind, csv_source)
                })
                .collect();
            statement
                .execute(params_from_iter(params))
                .context("insert row into in-memory table")?;
        }
        Ok(())
    })();
    match import_result {
        Ok(()) => {
            conn.execute_batch("COMMIT")
                .context("commit in-memory import")?;
            Ok(())
        }
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SqlToken {
    Word(String),
    Semicolon,
    Other,
}

fn lex_sql(sql: &str) -> Result<Vec<SqlToken>> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'-' && index + 1 < bytes.len() && bytes[index + 1] == b'-' {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if byte == b'/' && index + 1 < bytes.len() && bytes[index + 1] == b'*' {
            index += 2;
            let mut closed = false;
            while index + 1 < bytes.len() {
                if bytes[index] == b'*' && bytes[index + 1] == b'/' {
                    index += 2;
                    closed = true;
                    break;
                }
                index += 1;
            }
            if !closed {
                bail!("unterminated block comment in SQL");
            }
            continue;
        }
        if byte == b'\'' || byte == b'"' || byte == b'`' {
            let quote = byte;
            index += 1;
            let mut closed = false;
            while index < bytes.len() {
                if bytes[index] == quote {
                    if index + 1 < bytes.len() && bytes[index + 1] == quote {
                        index += 2;
                        continue;
                    }
                    index += 1;
                    closed = true;
                    break;
                }
                index += 1;
            }
            if !closed {
                bail!("unterminated quoted string or identifier in SQL");
            }
            tokens.push(SqlToken::Other);
            continue;
        }
        if byte == b'[' {
            index += 1;
            let mut closed = false;
            while index < bytes.len() {
                if bytes[index] == b']' {
                    index += 1;
                    closed = true;
                    break;
                }
                index += 1;
            }
            if !closed {
                bail!("unterminated bracketed identifier in SQL");
            }
            tokens.push(SqlToken::Other);
            continue;
        }
        if byte == b';' {
            tokens.push(SqlToken::Semicolon);
            index += 1;
            continue;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = index;
            index += 1;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric()
                    || bytes[index] == b'_'
                    || bytes[index] == b'$')
            {
                index += 1;
            }
            tokens.push(SqlToken::Word(sql[start..index].to_ascii_lowercase()));
            continue;
        }
        tokens.push(SqlToken::Other);
        index += 1;
    }
    Ok(tokens)
}

const FORBIDDEN_SQL_KEYWORDS: &[&str] = &[
    "insert",
    "update",
    "delete",
    "create",
    "drop",
    "alter",
    "attach",
    "detach",
    "pragma",
    "vacuum",
    "reindex",
    "analyze",
    "begin",
    "commit",
    "rollback",
    "savepoint",
    "release",
    "load_extension",
    "writefile",
    "readfile",
    "edit",
    "writable_schema",
    "fts3_tokenizer",
];

/// Static checks for a single read-only SQL statement. SQLite's own
/// `Statement::readonly()` and `PRAGMA query_only=ON` are used as further
/// defence in depth when the query runs.
fn validate_read_only_sql(sql: &str) -> Result<()> {
    let tokens = lex_sql(sql)?;
    if tokens.is_empty() {
        bail!("SQL query is empty");
    }
    let Some(first_word_index) = tokens
        .iter()
        .position(|token| matches!(token, SqlToken::Word(_)))
    else {
        bail!("SQL query must start with SELECT or WITH");
    };
    if tokens[..first_word_index]
        .iter()
        .any(|token| matches!(token, SqlToken::Semicolon))
    {
        bail!("SQL query must contain exactly one statement");
    }
    let SqlToken::Word(first_word) = &tokens[first_word_index] else {
        unreachable!("first word index was found above");
    };
    if first_word != "select" && first_word != "with" {
        bail!(
            "only read-only SELECT or WITH ... SELECT statements are allowed (got '{first_word}')"
        );
    }
    let mut seen_semicolon = false;
    for token in tokens.iter().skip(first_word_index) {
        match token {
            SqlToken::Semicolon => seen_semicolon = true,
            SqlToken::Word(word) => {
                if seen_semicolon {
                    bail!("only a single SQL statement is allowed");
                }
                if FORBIDDEN_SQL_KEYWORDS.contains(&word.as_str()) {
                    bail!(
                        "statement is not read-only: keyword '{word}' is not allowed (only SELECT / WITH ... SELECT)"
                    );
                }
            }
            SqlToken::Other => {
                if seen_semicolon {
                    bail!("only a single SQL statement is allowed");
                }
            }
        }
    }
    Ok(())
}

struct QueryWatchdog {
    done: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl QueryWatchdog {
    fn start(conn: &Connection, timeout_ms: u64, timed_out: Arc<AtomicBool>) -> Option<Self> {
        if timeout_ms == 0 {
            return None;
        }
        let interrupt = conn.get_interrupt_handle();
        let done = Arc::new(AtomicBool::new(false));
        let done_thread = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            let start = Instant::now();
            while !done_thread.load(Ordering::SeqCst) {
                if start.elapsed() >= Duration::from_millis(timeout_ms) {
                    timed_out.store(true, Ordering::SeqCst);
                    interrupt.interrupt();
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Some(Self {
            done,
            handle: Some(handle),
        })
    }
}

impl Drop for QueryWatchdog {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn sqlite_error(
    action: &str,
    error: rusqlite::Error,
    timed_out: &Arc<AtomicBool>,
    timeout_ms: u64,
) -> anyhow::Error {
    if timed_out.load(Ordering::SeqCst) {
        anyhow!(
            "query exceeded the {} ms time limit while trying to {action} (use --timeout-ms 0 to disable the limit)",
            timeout_ms
        )
    } else {
        anyhow!(error).context(format!("failed to {action}"))
    }
}

#[derive(Debug, Clone)]
struct QueryResult {
    columns: Vec<String>,
    rows: Vec<Map<String, Value>>,
    truncated: bool,
}

fn value_ref_to_json(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => json!(number),
        ValueRef::Real(number) => serde_json::Number::from_f64(number)
            .map(Value::Number)
            .unwrap_or_else(|| {
                Value::String(if number.is_nan() {
                    "NaN".to_string()
                } else if number.is_sign_positive() {
                    "Infinity".to_string()
                } else {
                    "-Infinity".to_string()
                })
            }),
        ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Value::String(format!(
            "base64:{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )),
    }
}

fn run_query(
    dataset: &Dataset,
    sql: &str,
    table: &str,
    max_rows: usize,
    timeout_ms: u64,
) -> Result<QueryResult> {
    validate_read_only_sql(sql)?;
    if dataset.columns.is_empty() {
        bail!("input has no columns (empty data); cannot create a query table");
    }
    let conn = Connection::open_in_memory().context("open in-memory SQLite database")?;
    load_into_sqlite(dataset, table, &conn)?;
    if !table.eq_ignore_ascii_case("data") {
        conn.execute_batch(&format!(
            "CREATE VIEW {} AS SELECT * FROM {}",
            quote_ident("data"),
            quote_ident(table)
        ))
        .context("create data view")?;
    }
    conn.execute_batch("PRAGMA query_only = ON")
        .context("enable SQLite query_only mode")?;

    let timed_out = Arc::new(AtomicBool::new(false));
    let _watchdog = QueryWatchdog::start(&conn, timeout_ms, Arc::clone(&timed_out));

    let mut statement = conn
        .prepare(sql)
        .map_err(|error| sqlite_error("prepare query", error, &timed_out, timeout_ms))?;
    if !statement.readonly() {
        bail!("only read-only SELECT / WITH ... SELECT statements are allowed");
    }
    let raw_columns: Vec<String> = statement
        .column_names()
        .iter()
        .map(|name| name.to_string())
        .collect();
    let columns = dedupe_output_columns(&raw_columns);

    let mut query_rows = statement
        .query([])
        .map_err(|error| sqlite_error("execute query", error, &timed_out, timeout_ms))?;
    let mut rows = Vec::new();
    let mut truncated = false;
    loop {
        let row = query_rows
            .next()
            .map_err(|error| sqlite_error("read query results", error, &timed_out, timeout_ms))?;
        let Some(row) = row else {
            break;
        };
        if max_rows > 0 && rows.len() >= max_rows {
            truncated = true;
            break;
        }
        let mut object = Map::new();
        for (index, column) in columns.iter().enumerate() {
            let value = row.get_ref(index).map_err(|error| {
                sqlite_error("read query results", error, &timed_out, timeout_ms)
            })?;
            object.insert(column.clone(), value_ref_to_json(value));
        }
        rows.push(object);
    }
    Ok(QueryResult {
        columns,
        rows,
        truncated,
    })
}

// ---------------------------------------------------------------------------
// Rendering query results
// ---------------------------------------------------------------------------

fn cell_for_table(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_string(),
        Value::String(text) => text
            .replace('\\', "\\\\")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t"),
        other => other.to_string(),
    }
}

fn render_aligned_table(headers: &[String], rows: &[Vec<String>]) -> String {
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(index, header)| {
            rows.iter()
                .map(|row| row.get(index).map(|cell| cell.chars().count()).unwrap_or(0))
                .fold(header.chars().count(), usize::max)
        })
        .collect();
    let format_row = |cells: &[String]| -> String {
        let mut line = String::new();
        for (index, width) in widths.iter().enumerate() {
            if index > 0 {
                line.push_str(" | ");
            }
            let cell = cells.get(index).map(String::as_str).unwrap_or("");
            line.push_str(cell);
            let used = cell.chars().count();
            if index + 1 < widths.len() {
                for _ in used..*width {
                    line.push(' ');
                }
            }
        }
        line.trim_end().to_string()
    };
    let header_line = format_row(headers);
    let separator = widths
        .iter()
        .map(|width| "-".repeat(*width))
        .collect::<Vec<_>>()
        .join("-+-");
    let mut output = String::new();
    output.push_str(&header_line);
    output.push('\n');
    output.push_str(&separator);
    output.push('\n');
    for row in rows {
        output.push_str(&format_row(row));
        output.push('\n');
    }
    output
}

fn render_query_result(format: QueryFormat, result: &QueryResult) -> Result<String> {
    let rows_as_values: Vec<Value> = result
        .rows
        .iter()
        .map(|row| Value::Object(row.clone()))
        .collect();
    match format {
        QueryFormat::Json => {
            let mut text = serde_json::to_string_pretty(&Value::Array(rows_as_values))
                .context("serialize JSON result")?;
            text.push('\n');
            Ok(text)
        }
        QueryFormat::Jsonl => {
            let mut output = String::new();
            for row in &result.rows {
                output.push_str(
                    &serde_json::to_string(&Value::Object(row.clone()))
                        .context("serialize JSONL result")?,
                );
                output.push('\n');
            }
            Ok(output)
        }
        QueryFormat::Csv => {
            let mut writer = csv::WriterBuilder::new()
                .terminator(csv::Terminator::Any(b'\n'))
                .from_writer(Vec::new());
            writer
                .write_record(&result.columns)
                .context("write CSV header")?;
            for row in &result.rows {
                let record: Vec<String> = result
                    .columns
                    .iter()
                    .map(|column| match row.get(column).unwrap_or(&Value::Null) {
                        Value::Null => String::new(),
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    })
                    .collect();
                writer.write_record(&record).context("write CSV row")?;
            }
            writer.flush().context("flush CSV output")?;
            let bytes = writer
                .into_inner()
                .map_err(|error| anyhow!("failed to finish CSV output: {error}"))?;
            String::from_utf8(bytes).context("CSV output was not valid UTF-8")
        }
        QueryFormat::Table => {
            let rows: Vec<Vec<String>> = result
                .rows
                .iter()
                .map(|row| {
                    result
                        .columns
                        .iter()
                        .map(|column| cell_for_table(row.get(column).unwrap_or(&Value::Null)))
                        .collect()
                })
                .collect();
            Ok(render_aligned_table(&result.columns, &rows))
        }
    }
}

fn run_query_command(args: &DataQueryArgs, ctx: &Context) -> Result<()> {
    let (label, text) = read_input_text(&args.input)?;
    let format = detect_source_format(&args.input, &text);
    let dataset = load_dataset(&text, format).with_context(|| format!("load {label}"))?;
    let table = sanitize_table_name(&args.input);
    let result = run_query(&dataset, &args.sql, &table, args.max_rows, args.timeout_ms)
        .with_context(|| format!("query {label}"))?;

    let mut warnings = dataset.warnings.clone();
    if result.truncated {
        warnings.push(format!(
            "result truncated to {} row(s); use --max-rows 0 to remove the limit",
            args.max_rows
        ));
    }

    if ctx.json {
        let data = json!({
            "table": table,
            "columns": result.columns,
            "rows": result.rows,
            "row_count": result.rows.len(),
            "truncated": result.truncated,
            "format": args.format.as_str(),
        });
        emit_json(&data, true, &warnings, &[]);
    } else {
        let rendered = render_query_result(args.format, &result)?;
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(rendered.as_bytes())
            .context("write query result to stdout")?;
        stdout.flush().context("flush query result")?;
        for warning in &warnings {
            eprintln!("warning: {warning}");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Diff
// ---------------------------------------------------------------------------

/// Canonical number text: integers without leading zeros/exponent; decimal
/// and exponent forms normalized through f64.
fn canonical_float(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    format!("{value}")
}

fn canonical_number(number: &serde_json::Number) -> String {
    if let Some(integer) = number.as_i64() {
        return integer.to_string();
    }
    if let Some(unsigned) = number.as_u64() {
        return unsigned.to_string();
    }
    canonical_float(number.as_f64().unwrap_or(f64::NAN))
}

/// Parse a plain decimal numeric string (no leading zeros, no surrounding
/// whitespace) into canonical number text. Strings such as `0012` deliberately
/// stay strings so identifiers with significant leading zeros do not collide.
fn canonical_number_from_text(text: &str) -> Option<String> {
    if text.is_empty() || text.trim() != text {
        return None;
    }
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(index) => (&text[..index], Some(&text[index + 1..])),
        None => (text, None),
    };
    let (integer_part, fraction_part) = match mantissa.split_once('.') {
        Some((integer, fraction)) => (integer, Some(fraction)),
        None => (mantissa, None),
    };
    let digits = integer_part
        .strip_prefix('-')
        .or_else(|| integer_part.strip_prefix('+'))
        .unwrap_or(integer_part);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if digits.len() > 1 && digits.starts_with('0') {
        return None;
    }
    if let Some(fraction) = fraction_part {
        if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
    }
    if let Some(exponent) = exponent {
        let unsigned = exponent
            .strip_prefix('+')
            .or_else(|| exponent.strip_prefix('-'))
            .unwrap_or(exponent);
        if unsigned.is_empty() || !unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
    }
    if fraction_part.is_none() && exponent.is_none() {
        if let Ok(integer) = text.parse::<i128>() {
            return Some(if integer == 0 {
                "0".to_string()
            } else {
                integer.to_string()
            });
        }
        let float: f64 = text.parse().ok()?;
        if !float.is_finite() {
            return None;
        }
        return Some(canonical_float(float));
    }
    let float: f64 = text.parse().ok()?;
    if !float.is_finite() {
        return None;
    }
    Some(canonical_float(float))
}

/// Canonical form used to compare values across CSV strings and JSON types.
/// Numeric strings without leading zeros compare equal to JSON numbers, and
/// `"true"`/`"false"` compare equal to JSON booleans. Objects sort keys.
fn canonical_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => format!("bool:{flag}"),
        Value::Number(number) => format!("num:{}", canonical_number(number)),
        Value::String(text) => {
            if let Some(number) = canonical_number_from_text(text) {
                format!("num:{number}")
            } else if text == "true" || text == "false" {
                format!("bool:{text}")
            } else {
                // Length-prefix strings to avoid delimiter collisions.
                format!("str:{}:{text}", text.len())
            }
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_value).collect();
            format!("arr:[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_default(),
                        canonical_value(&map[*key])
                    )
                })
                .collect();
            format!("obj:{{{}}}", parts.join(","))
        }
    }
}

fn values_equal(left: &Value, right: &Value) -> bool {
    canonical_value(left) == canonical_value(right)
}

fn union_columns(old: &Dataset, new: &Dataset) -> Vec<String> {
    let mut columns = old.columns.clone();
    for column in &new.columns {
        if !columns.contains(column) {
            columns.push(column.clone());
        }
    }
    columns
}

fn changes_between_rows(
    columns: &[String],
    old_row: &Map<String, Value>,
    new_row: &Map<String, Value>,
) -> Map<String, Value> {
    let mut changes = Map::new();
    for column in columns {
        let old_value = old_row.get(column).unwrap_or(&Value::Null);
        let new_value = new_row.get(column).unwrap_or(&Value::Null);
        if !values_equal(old_value, new_value) {
            changes.insert(column.clone(), json!({"old": old_value, "new": new_value}));
        }
    }
    changes
}

fn canonical_key(keys: &[String], row: &Map<String, Value>) -> String {
    let parts: Vec<String> = keys
        .iter()
        .map(|key| canonical_value(row.get(key).unwrap_or(&Value::Null)))
        .collect();
    serde_json::to_string(&parts).unwrap_or_default()
}

fn key_object(keys: &[String], row: &Map<String, Value>) -> Value {
    let mut object = Map::new();
    for key in keys {
        object.insert(key.clone(), row.get(key).cloned().unwrap_or(Value::Null));
    }
    Value::Object(object)
}

fn display_key_values(keys: &[String], row: &Map<String, Value>) -> String {
    keys.iter()
        .map(|key| format!("{key}={}", row.get(key).unwrap_or(&Value::Null)))
        .collect::<Vec<_>>()
        .join(", ")
}

type KeyedRows = BTreeMap<String, (usize, Map<String, Value>)>;

fn index_by_key(dataset: &Dataset, keys: &[String], label: &str) -> Result<KeyedRows> {
    let mut index: KeyedRows = BTreeMap::new();
    for (row_index, row) in dataset.records.iter().enumerate() {
        let canonical = canonical_key(keys, row);
        if let Some((previous_index, previous_row)) = index.get(&canonical) {
            bail!(
                "duplicate key in {label} data: {} (records {} and {}); use a unique key or --key with more columns",
                display_key_values(keys, previous_row),
                previous_index + 1,
                row_index + 1
            );
        }
        index.insert(canonical, (row_index, row.clone()));
    }
    Ok(index)
}

fn parse_key_columns(key: &str) -> Result<Vec<String>> {
    let mut columns = Vec::new();
    for part in key.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if !columns.iter().any(|existing| existing == part) {
            columns.push(part.to_string());
        }
    }
    if columns.is_empty() {
        bail!("--key must contain at least one column name");
    }
    Ok(columns)
}

fn diff_datasets(old: &Dataset, new: &Dataset, key: Option<&str>) -> Result<Value> {
    let key_columns = match key {
        Some(spec) => Some(parse_key_columns(spec)?),
        None => None,
    };
    let columns = union_columns(old, new);
    let mut added: Vec<Value> = Vec::new();
    let mut removed: Vec<Value> = Vec::new();
    let mut changed: Vec<Value> = Vec::new();
    let mut unchanged = 0usize;

    if let Some(keys) = &key_columns {
        let old_columns: BTreeSet<&str> = old.columns.iter().map(String::as_str).collect();
        let new_columns: BTreeSet<&str> = new.columns.iter().map(String::as_str).collect();
        for key in keys {
            if !old_columns.contains(key.as_str()) {
                bail!(
                    "key column '{key}' is not present in old data (available: {})",
                    available_columns(&old.columns)
                );
            }
            if !new_columns.contains(key.as_str()) {
                bail!(
                    "key column '{key}' is not present in new data (available: {})",
                    available_columns(&new.columns)
                );
            }
        }
        let old_index = index_by_key(old, keys, "old")?;
        let new_index = index_by_key(new, keys, "new")?;
        let all_keys: BTreeSet<String> =
            old_index.keys().chain(new_index.keys()).cloned().collect();
        for key in all_keys {
            match (old_index.get(&key), new_index.get(&key)) {
                (Some((_, old_row)), Some((_, new_row))) => {
                    let changes = changes_between_rows(&columns, old_row, new_row);
                    if changes.is_empty() {
                        unchanged += 1;
                    } else {
                        changed.push(json!({
                            "key": key_object(keys, new_row),
                            "changes": Value::Object(changes),
                        }));
                    }
                }
                (Some((_, old_row)), None) => removed.push(Value::Object(old_row.clone())),
                (None, Some((_, new_row))) => added.push(Value::Object(new_row.clone())),
                (None, None) => {}
            }
        }
    } else {
        let row_count = old.records.len().max(new.records.len());
        for row_index in 0..row_count {
            match (old.records.get(row_index), new.records.get(row_index)) {
                (Some(old_row), Some(new_row)) => {
                    let changes = changes_between_rows(&columns, old_row, new_row);
                    if changes.is_empty() {
                        unchanged += 1;
                    } else {
                        changed.push(json!({
                            "key": {"index": row_index},
                            "changes": Value::Object(changes),
                        }));
                    }
                }
                (Some(old_row), None) => removed.push(Value::Object(old_row.clone())),
                (None, Some(new_row)) => added.push(Value::Object(new_row.clone())),
                (None, None) => {}
            }
        }
    }

    let key_value = match &key_columns {
        Some(keys) => json!(keys),
        None => Value::Null,
    };
    let mut warnings = old.warnings.clone();
    for warning in &new.warnings {
        if !warnings.contains(warning) {
            warnings.push(warning.clone());
        }
    }
    Ok(json!({
        "added": added,
        "removed": removed,
        "changed": changed,
        "summary": {
            "old_rows": old.records.len(),
            "new_rows": new.records.len(),
            "added": added.len(),
            "removed": removed.len(),
            "changed": changed.len(),
            "unchanged": unchanged,
            "key": key_value,
            "mode": if key_columns.is_some() { "keyed" } else { "positional" },
        },
        "warnings": warnings,
    }))
}

fn available_columns(columns: &[String]) -> String {
    if columns.is_empty() {
        "(no columns)".to_string()
    } else {
        columns.join(", ")
    }
}

fn summary_metric_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn render_diff_summary(format: DiffFormat, report: &Value) -> Result<String> {
    let summary = report
        .get("summary")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("internal error: diff report is missing summary"))?;
    match format {
        DiffFormat::Json => {
            let mut text = serde_json::to_string_pretty(report).context("serialize diff report")?;
            text.push('\n');
            Ok(text)
        }
        DiffFormat::Csv => {
            let mut writer = csv::WriterBuilder::new()
                .terminator(csv::Terminator::Any(b'\n'))
                .from_writer(Vec::new());
            writer
                .write_record(["metric", "value"])
                .context("write CSV header")?;
            for (metric, value) in summary {
                writer
                    .write_record([metric.as_str(), &summary_metric_value(value)])
                    .context("write CSV row")?;
            }
            writer.flush().context("flush CSV output")?;
            let bytes = writer
                .into_inner()
                .map_err(|error| anyhow!("failed to finish CSV output: {error}"))?;
            String::from_utf8(bytes).context("CSV output was not valid UTF-8")
        }
        DiffFormat::Table => {
            let headers = vec!["metric".to_string(), "value".to_string()];
            let rows: Vec<Vec<String>> = summary
                .iter()
                .map(|(metric, value)| vec![metric.clone(), summary_metric_value(value)])
                .collect();
            Ok(render_aligned_table(&headers, &rows))
        }
    }
}

fn run_diff_command(args: &DataDiffArgs, ctx: &Context) -> Result<()> {
    if args.old == Path::new("-") && args.new == Path::new("-") {
        bail!("only one of the two diff inputs can read from stdin");
    }
    let (old_label, old_text) = read_input_text(&args.old)?;
    let old_format = detect_source_format(&args.old, &old_text);
    let old_dataset =
        load_dataset(&old_text, old_format).with_context(|| format!("load {old_label}"))?;
    let (new_label, new_text) = read_input_text(&args.new)?;
    let new_format = detect_source_format(&args.new, &new_text);
    let new_dataset =
        load_dataset(&new_text, new_format).with_context(|| format!("load {new_label}"))?;
    let report = diff_datasets(&old_dataset, &new_dataset, args.key.as_deref())?;

    if ctx.json {
        json_ok(&report);
    } else {
        let rendered = render_diff_summary(args.format, &report)?;
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(rendered.as_bytes())
            .context("write diff report to stdout")?;
        stdout.flush().context("flush diff report")?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// JSON Schema subset for `data validate`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsonType {
    String,
    Number,
    Integer,
    Boolean,
    Object,
    Array,
    Null,
}

impl JsonType {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "string" => Some(Self::String),
            "number" => Some(Self::Number),
            "integer" => Some(Self::Integer),
            "boolean" => Some(Self::Boolean),
            "object" => Some(Self::Object),
            "array" => Some(Self::Array),
            "null" => Some(Self::Null),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Number => "number",
            Self::Integer => "integer",
            Self::Boolean => "boolean",
            Self::Object => "object",
            Self::Array => "array",
            Self::Null => "null",
        }
    }

    fn matches(self, value: &Value) -> bool {
        match (self, value) {
            (Self::String, Value::String(_)) => true,
            (Self::Number, Value::Number(_)) => true,
            (Self::Integer, Value::Number(number)) => {
                if number.is_i64() || number.is_u64() {
                    true
                } else {
                    number.as_f64().is_some_and(|number| number.fract() == 0.0)
                }
            }
            (Self::Boolean, Value::Bool(_)) => true,
            (Self::Object, Value::Object(_)) => true,
            (Self::Array, Value::Array(_)) => true,
            (Self::Null, Value::Null) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormatKind {
    Date,
    DateTime,
    Email,
    Uuid,
    Uri,
}

impl FormatKind {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "date" => Some(Self::Date),
            "date-time" => Some(Self::DateTime),
            "email" => Some(Self::Email),
            "uuid" => Some(Self::Uuid),
            "uri" => Some(Self::Uri),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum ItemsSchema {
    Single(Box<CompiledSchema>),
    Tuple(Vec<CompiledSchema>),
}

#[derive(Clone)]
struct SchemaNode {
    types: Option<Vec<JsonType>>,
    required: Vec<String>,
    properties: Vec<(String, CompiledSchema)>,
    additional_properties: Option<Box<CompiledSchema>>,
    enum_values: Option<Vec<Value>>,
    const_value: Option<Value>,
    minimum: Option<f64>,
    maximum: Option<f64>,
    exclusive_minimum: Option<f64>,
    exclusive_maximum: Option<f64>,
    multiple_of: Option<f64>,
    min_length: Option<u64>,
    max_length: Option<u64>,
    pattern: Option<(String, Regex)>,
    items: Option<ItemsSchema>,
    additional_items: Option<Box<CompiledSchema>>,
    min_items: Option<u64>,
    max_items: Option<u64>,
    unique_items: bool,
    format: Option<FormatKind>,
}

#[derive(Clone)]
enum CompiledSchema {
    Bool(bool),
    Ref(String),
    Node(Box<SchemaNode>),
}

impl CompiledSchema {
    fn is_false(&self) -> bool {
        matches!(self, CompiledSchema::Bool(false))
    }
}

struct CompiledSchemaSet {
    root: CompiledSchema,
    refs: BTreeMap<String, CompiledSchema>,
}

struct SchemaCompiler {
    root_value: Value,
    refs: BTreeMap<String, CompiledSchema>,
    in_progress: Vec<String>,
    warnings: Vec<String>,
    warning_seen: BTreeSet<String>,
}

const SCHEMA_METADATA_KEYWORDS: &[&str] = &[
    "$schema",
    "$id",
    "id",
    "title",
    "description",
    "default",
    "examples",
    "example",
    "readOnly",
    "writeOnly",
    "deprecated",
    "$comment",
    "definitions",
    "$defs",
    "$anchor",
    "$vocabulary",
    "contentEncoding",
    "contentMediaType",
];

fn escape_pointer_segment(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

impl SchemaCompiler {
    fn warn(&mut self, message: String) {
        if self.warning_seen.insert(message.clone()) {
            self.warnings.push(message);
        }
    }

    fn resolve_ref(&self, reference: &str) -> Result<(String, Value)> {
        if !reference.starts_with('#') {
            bail!(
                "remote or relative $ref '{reference}' is not supported; only local JSON Pointer references (#/definitions/..., #/$defs/...) are supported"
            );
        }
        if reference == "#" {
            return Ok(("#".to_string(), self.root_value.clone()));
        }
        let fragment = &reference[1..];
        if !fragment.starts_with('/') {
            bail!(
                "unsupported $ref '{reference}': only JSON Pointer fragments such as #/definitions/Name are supported"
            );
        }
        let mut current = &self.root_value;
        let mut normalized_segments = Vec::new();
        for raw_segment in fragment.split('/').skip(1) {
            let decoded = percent_decode(raw_segment)
                .replace("~1", "/")
                .replace("~0", "~");
            current = match current {
                Value::Object(map) => map.get(&decoded).ok_or_else(|| {
                    anyhow!("unresolved $ref '{reference}': no member named '{decoded}'")
                })?,
                Value::Array(items) => {
                    let index: usize = decoded.parse().map_err(|_| {
                        anyhow!("unresolved $ref '{reference}': '{decoded}' is not an array index")
                    })?;
                    items.get(index).ok_or_else(|| {
                        anyhow!(
                            "unresolved $ref '{reference}': array index {index} is out of range"
                        )
                    })?
                }
                _ => bail!(
                    "unresolved $ref '{reference}': cannot descend into a non-container value"
                ),
            };
            normalized_segments.push(decoded);
        }
        let pointer = format!(
            "#/{}",
            normalized_segments
                .iter()
                .map(|segment| escape_pointer_segment(segment))
                .collect::<Vec<_>>()
                .join("/")
        );
        Ok((pointer, current.clone()))
    }

    fn compile_root(&mut self) -> Result<(CompiledSchema, BTreeMap<String, CompiledSchema>)> {
        let root_value = self.root_value.clone();
        self.in_progress.push("#".to_string());
        let compiled = self.compile(&root_value, "#");
        self.in_progress.pop();
        let root = compiled?;
        self.refs.insert("#".to_string(), root.clone());
        self.check_ref_cycles()?;
        Ok((root, std::mem::take(&mut self.refs)))
    }

    fn check_ref_cycles(&self) -> Result<()> {
        for start in self.refs.keys() {
            let mut seen: Vec<&str> = Vec::new();
            let mut pointer = start.as_str();
            loop {
                if seen.contains(&pointer) {
                    bail!(
                        "invalid schema: circular $ref chain detected ({})",
                        seen.join(" -> ")
                    );
                }
                seen.push(pointer);
                let schema = if pointer == "#" {
                    &self.refs["#"]
                } else {
                    match self.refs.get(pointer) {
                        Some(schema) => schema,
                        None => break,
                    }
                };
                match schema {
                    CompiledSchema::Ref(next) => {
                        if next == "#" {
                            pointer = "#";
                        } else {
                            pointer = next.as_str();
                        }
                    }
                    _ => break,
                }
            }
        }
        Ok(())
    }

    fn compile(&mut self, schema: &Value, pointer: &str) -> Result<CompiledSchema> {
        match schema {
            Value::Bool(flag) => Ok(CompiledSchema::Bool(*flag)),
            Value::Object(map) => self.compile_object(map, pointer),
            _ => bail!("invalid schema at {pointer}: expected an object or boolean"),
        }
    }

    fn compile_object(
        &mut self,
        map: &Map<String, Value>,
        pointer: &str,
    ) -> Result<CompiledSchema> {
        if let Some(reference_value) = map.get("$ref") {
            let reference = reference_value
                .as_str()
                .ok_or_else(|| anyhow!("invalid schema at {pointer}: $ref must be a string"))?;
            let (target_pointer, target_value) = self
                .resolve_ref(reference)
                .with_context(|| format!("invalid schema at {pointer}"))?;
            if self.refs.contains_key(&target_pointer) {
                return Ok(CompiledSchema::Ref(target_pointer));
            }
            if self.in_progress.iter().any(|item| item == &target_pointer) {
                if target_pointer == pointer {
                    bail!(
                        "invalid schema at {pointer}: circular $ref '{reference}' does not advance into the instance"
                    );
                }
                return Ok(CompiledSchema::Ref(target_pointer));
            }
            self.in_progress.push(target_pointer.clone());
            let compiled = self.compile(&target_value, &target_pointer);
            self.in_progress.pop();
            let compiled = compiled?;
            self.refs.insert(target_pointer.clone(), compiled);
            return Ok(CompiledSchema::Ref(target_pointer));
        }

        let mut node = SchemaNode {
            types: None,
            required: Vec::new(),
            properties: Vec::new(),
            additional_properties: None,
            enum_values: None,
            const_value: None,
            minimum: None,
            maximum: None,
            exclusive_minimum: None,
            exclusive_maximum: None,
            multiple_of: None,
            min_length: None,
            max_length: None,
            pattern: None,
            items: None,
            additional_items: None,
            min_items: None,
            max_items: None,
            unique_items: false,
            format: None,
        };

        for (keyword, value) in map {
            match keyword.as_str() {
                "type" => {
                    let names: Vec<&Value> = match value {
                        Value::String(_) => vec![value],
                        Value::Array(items) => items.iter().collect(),
                        _ => bail!(
                            "invalid schema at {pointer}: 'type' must be a string or an array of strings"
                        ),
                    };
                    let mut types = Vec::new();
                    for name_value in names {
                        let name = name_value.as_str().ok_or_else(|| {
                            anyhow!("invalid schema at {pointer}: 'type' entries must be strings")
                        })?;
                        let parsed = JsonType::parse(name).ok_or_else(|| {
                            anyhow!("invalid schema at {pointer}: unknown type '{name}'")
                        })?;
                        if !types.contains(&parsed) {
                            types.push(parsed);
                        }
                    }
                    node.types = Some(types);
                }
                "required" => {
                    let items = value.as_array().ok_or_else(|| {
                        anyhow!(
                            "invalid schema at {pointer}: 'required' must be an array of strings"
                        )
                    })?;
                    for item in items {
                        let name = item.as_str().ok_or_else(|| {
                            anyhow!(
                                "invalid schema at {pointer}: 'required' entries must be strings"
                            )
                        })?;
                        if !node.required.iter().any(|existing| existing == name) {
                            node.required.push(name.to_string());
                        }
                    }
                }
                "properties" => {
                    let properties = value.as_object().ok_or_else(|| {
                        anyhow!("invalid schema at {pointer}: 'properties' must be an object")
                    })?;
                    for (name, subschema) in properties {
                        let child_pointer =
                            format!("{pointer}/properties/{}", escape_pointer_segment(name));
                        let compiled = self.compile(subschema, &child_pointer)?;
                        node.properties.push((name.clone(), compiled));
                    }
                }
                "additionalProperties" => {
                    let child_pointer = format!("{pointer}/additionalProperties");
                    node.additional_properties =
                        Some(Box::new(self.compile(value, &child_pointer)?));
                }
                "enum" => {
                    let items = value.as_array().ok_or_else(|| {
                        anyhow!("invalid schema at {pointer}: 'enum' must be an array")
                    })?;
                    node.enum_values = Some(items.clone());
                }
                "const" => node.const_value = Some(value.clone()),
                "minimum" => node.minimum = Some(schema_number(value, pointer, "minimum")?),
                "maximum" => node.maximum = Some(schema_number(value, pointer, "maximum")?),
                "exclusiveMinimum" => {
                    if value.is_boolean() {
                        bail!("invalid schema at {pointer}: boolean 'exclusiveMinimum' (draft-04 style) is not supported; use a number");
                    }
                    node.exclusive_minimum =
                        Some(schema_number(value, pointer, "exclusiveMinimum")?);
                }
                "exclusiveMaximum" => {
                    if value.is_boolean() {
                        bail!("invalid schema at {pointer}: boolean 'exclusiveMaximum' (draft-04 style) is not supported; use a number");
                    }
                    node.exclusive_maximum =
                        Some(schema_number(value, pointer, "exclusiveMaximum")?);
                }
                "multipleOf" => {
                    let multiple = schema_number(value, pointer, "multipleOf")?;
                    if multiple <= 0.0 {
                        bail!("invalid schema at {pointer}: 'multipleOf' must be greater than 0");
                    }
                    node.multiple_of = Some(multiple);
                }
                "minLength" => node.min_length = Some(schema_uint(value, pointer, "minLength")?),
                "maxLength" => node.max_length = Some(schema_uint(value, pointer, "maxLength")?),
                "pattern" => {
                    let pattern = value.as_str().ok_or_else(|| {
                        anyhow!("invalid schema at {pointer}: 'pattern' must be a string")
                    })?;
                    let regex = Regex::new(pattern).map_err(|error| {
                        anyhow!(
                            "invalid schema at {pointer}: invalid 'pattern' regex '{pattern}': {error}"
                        )
                    })?;
                    node.pattern = Some((pattern.to_string(), regex));
                }
                "items" => match value {
                    Value::Array(items) => {
                        let mut compiled = Vec::with_capacity(items.len());
                        for (index, item) in items.iter().enumerate() {
                            let child_pointer = format!("{pointer}/items/{index}");
                            compiled.push(self.compile(item, &child_pointer)?);
                        }
                        node.items = Some(ItemsSchema::Tuple(compiled));
                    }
                    _ => {
                        let child_pointer = format!("{pointer}/items");
                        node.items = Some(ItemsSchema::Single(Box::new(
                            self.compile(value, &child_pointer)?,
                        )));
                    }
                },
                "additionalItems" => {
                    let child_pointer = format!("{pointer}/additionalItems");
                    node.additional_items = Some(Box::new(self.compile(value, &child_pointer)?));
                }
                "minItems" => node.min_items = Some(schema_uint(value, pointer, "minItems")?),
                "maxItems" => node.max_items = Some(schema_uint(value, pointer, "maxItems")?),
                "uniqueItems" => {
                    node.unique_items = value.as_bool().ok_or_else(|| {
                        anyhow!("invalid schema at {pointer}: 'uniqueItems' must be a boolean")
                    })?;
                }
                "format" => {
                    let name = value.as_str().ok_or_else(|| {
                        anyhow!("invalid schema at {pointer}: 'format' must be a string")
                    })?;
                    match FormatKind::parse(name) {
                        Some(format) => node.format = Some(format),
                        None => self.warn(format!(
                            "schema format '{name}' is not supported and was ignored"
                        )),
                    }
                }
                _ if SCHEMA_METADATA_KEYWORDS.contains(&keyword.as_str()) => {}
                other => self.warn(format!(
                    "schema keyword '{other}' is not supported and was ignored"
                )),
            }
        }
        Ok(CompiledSchema::Node(Box::new(node)))
    }
}

fn schema_number(value: &Value, pointer: &str, keyword: &str) -> Result<f64> {
    match value {
        Value::Number(number) => number
            .as_f64()
            .filter(|number| number.is_finite())
            .ok_or_else(|| {
                anyhow!("invalid schema at {pointer}: '{keyword}' must be a finite number")
            }),
        _ => bail!("invalid schema at {pointer}: '{keyword}' must be a number"),
    }
}

fn schema_uint(value: &Value, pointer: &str, keyword: &str) -> Result<u64> {
    if let Some(unsigned) = value.as_u64() {
        return Ok(unsigned);
    }
    if let Some(float) = value.as_f64() {
        if float.is_finite() && float >= 0.0 && float.fract() == 0.0 && float <= u64::MAX as f64 {
            return Ok(float as u64);
        }
    }
    bail!("invalid schema at {pointer}: '{keyword}' must be a non-negative integer")
}

fn compile_schema(schema: &Value) -> Result<(CompiledSchemaSet, Vec<String>)> {
    let mut compiler = SchemaCompiler {
        root_value: schema.clone(),
        refs: BTreeMap::new(),
        in_progress: Vec::new(),
        warnings: Vec::new(),
        warning_seen: BTreeSet::new(),
    };
    let (root, refs) = compiler.compile_root()?;
    Ok((CompiledSchemaSet { root, refs }, compiler.warnings))
}

fn numbers_equal(left: &serde_json::Number, right: &serde_json::Number) -> bool {
    if let (Some(left), Some(right)) = (left.as_i64(), right.as_i64()) {
        return left == right;
    }
    if let (Some(left), Some(right)) = (left.as_u64(), right.as_u64()) {
        return left == right;
    }
    match (left.as_f64(), right.as_f64()) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn json_values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(left), Value::Bool(right)) => left == right,
        (Value::String(left), Value::String(right)) => left == right,
        (Value::Number(left), Value::Number(right)) => numbers_equal(left, right),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right.iter())
                    .all(|(left, right)| json_values_equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, left_value)| {
                    right
                        .get(key)
                        .is_some_and(|right_value| json_values_equal(left_value, right_value))
                })
        }
        _ => false,
    }
}

fn format_valid(format: FormatKind, text: &str) -> bool {
    match format {
        FormatKind::Date => is_iso_date(text),
        FormatKind::DateTime => chrono::DateTime::parse_from_rfc3339(text).is_ok(),
        FormatKind::Email => {
            static EMAIL: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
            EMAIL
                .get_or_init(|| {
                    Regex::new(r"^[^\s@]+@[^\s@.][^\s@]*\.[^\s@]+$").expect("email regex")
                })
                .is_match(text)
        }
        FormatKind::Uuid => {
            static UUID: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
            UUID.get_or_init(|| {
                Regex::new(
                    r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$",
                )
                .expect("uuid regex")
            })
            .is_match(text)
        }
        FormatKind::Uri => {
            static URI: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
            URI.get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9+.\-]*:[^\s]+$").expect("uri regex"))
                .is_match(text)
        }
    }
}

fn is_iso_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes[..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..].iter().all(u8::is_ascii_digit)
    {
        return false;
    }
    chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
}

#[derive(Debug, Clone)]
struct ValidationError {
    index: usize,
    path: String,
    keyword: String,
    message: String,
}

impl ValidationError {
    fn to_json(&self) -> Value {
        json!({
            "index": self.index,
            "path": self.path,
            "keyword": self.keyword,
            "message": self.message,
        })
    }
}

#[derive(Debug, Clone, Default)]
struct ValidationReport {
    records: usize,
    errors: Vec<ValidationError>,
    warnings: Vec<String>,
}

impl ValidationReport {
    fn valid(&self) -> bool {
        self.errors.is_empty()
    }
}

struct Validator<'a> {
    schemas: &'a CompiledSchemaSet,
}

impl<'a> Validator<'a> {
    fn push_error(
        &self,
        errors: &mut Vec<ValidationError>,
        index: usize,
        path: &str,
        keyword: &str,
        message: String,
    ) {
        errors.push(ValidationError {
            index,
            path: path.to_string(),
            keyword: keyword.to_string(),
            message,
        });
    }

    fn validate(
        &self,
        schema: &CompiledSchema,
        value: &Value,
        path: &str,
        index: usize,
        errors: &mut Vec<ValidationError>,
        depth: usize,
    ) {
        if depth > 512 {
            self.push_error(
                errors,
                index,
                path,
                "$ref",
                "maximum validation recursion depth (512) exceeded; the schema may contain a recursive $ref"
                    .to_string(),
            );
            return;
        }
        match schema {
            CompiledSchema::Bool(true) => {}
            CompiledSchema::Bool(false) => self.push_error(
                errors,
                index,
                path,
                "false",
                "value is rejected by a 'false' schema".to_string(),
            ),
            CompiledSchema::Ref(pointer) => {
                let target = if pointer == "#" {
                    Some(&self.schemas.root)
                } else {
                    self.schemas.refs.get(pointer)
                };
                match target {
                    Some(target) => self.validate(target, value, path, index, errors, depth + 1),
                    None => self.push_error(
                        errors,
                        index,
                        path,
                        "$ref",
                        format!("internal error: unresolved compiled $ref '{pointer}'"),
                    ),
                }
            }
            CompiledSchema::Node(node) => {
                self.validate_node(node, value, path, index, errors, depth)
            }
        }
    }

    fn validate_node(
        &self,
        node: &SchemaNode,
        value: &Value,
        path: &str,
        index: usize,
        errors: &mut Vec<ValidationError>,
        depth: usize,
    ) {
        if let Some(types) = &node.types {
            if !types.iter().any(|json_type| json_type.matches(value)) {
                let expected = types
                    .iter()
                    .map(|json_type| format!("\"{}\"", json_type.as_str()))
                    .collect::<Vec<_>>()
                    .join(" or ");
                self.push_error(
                    errors,
                    index,
                    path,
                    "type",
                    format!(
                        "expected type {expected}, got \"{}\"",
                        value_type_name(value)
                    ),
                );
            }
        }
        if let Some(enum_values) = &node.enum_values {
            if !enum_values
                .iter()
                .any(|allowed| json_values_equal(value, allowed))
            {
                self.push_error(
                    errors,
                    index,
                    path,
                    "enum",
                    format!("value {value} is not one of the allowed enum values"),
                );
            }
        }
        if let Some(const_value) = &node.const_value {
            if !json_values_equal(value, const_value) {
                self.push_error(
                    errors,
                    index,
                    path,
                    "const",
                    format!("value {value} does not equal the required const value {const_value}"),
                );
            }
        }

        match value {
            Value::Number(number) => {
                let Some(number_value) = number.as_f64() else {
                    return;
                };
                if let Some(minimum) = node.minimum {
                    if number_value < minimum {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "minimum",
                            format!("value {number_value} is less than minimum {minimum}"),
                        );
                    }
                }
                if let Some(maximum) = node.maximum {
                    if number_value > maximum {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "maximum",
                            format!("value {number_value} is greater than maximum {maximum}"),
                        );
                    }
                }
                if let Some(minimum) = node.exclusive_minimum {
                    if number_value <= minimum {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "exclusiveMinimum",
                            format!(
                                "value {number_value} is not greater than exclusiveMinimum {minimum}"
                            ),
                        );
                    }
                }
                if let Some(maximum) = node.exclusive_maximum {
                    if number_value >= maximum {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "exclusiveMaximum",
                            format!(
                                "value {number_value} is not less than exclusiveMaximum {maximum}"
                            ),
                        );
                    }
                }
                if let Some(multiple) = node.multiple_of {
                    let quotient = number_value / multiple;
                    let tolerance = 1e-9 * quotient.abs().max(1.0);
                    if (quotient - quotient.round()).abs() > tolerance {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "multipleOf",
                            format!("value {number_value} is not a multiple of {multiple}"),
                        );
                    }
                }
            }
            Value::String(text) => {
                let length = text.chars().count() as u64;
                if let Some(minimum) = node.min_length {
                    if length < minimum {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "minLength",
                            format!("string length {length} is less than minLength {minimum}"),
                        );
                    }
                }
                if let Some(maximum) = node.max_length {
                    if length > maximum {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "maxLength",
                            format!("string length {length} is greater than maxLength {maximum}"),
                        );
                    }
                }
                if let Some((pattern, regex)) = &node.pattern {
                    if !regex.is_match(text) {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "pattern",
                            format!("string does not match pattern '{pattern}'"),
                        );
                    }
                }
                if let Some(format) = node.format {
                    if !format_valid(format, text) {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "format",
                            format!("string is not a valid {format:?} value"),
                        );
                    }
                }
            }
            Value::Array(items) => {
                let length = items.len() as u64;
                if let Some(minimum) = node.min_items {
                    if length < minimum {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "minItems",
                            format!("array length {length} is less than minItems {minimum}"),
                        );
                    }
                }
                if let Some(maximum) = node.max_items {
                    if length > maximum {
                        self.push_error(
                            errors,
                            index,
                            path,
                            "maxItems",
                            format!("array length {length} is greater than maxItems {maximum}"),
                        );
                    }
                }
                if node.unique_items {
                    let mut duplicate_found = false;
                    'outer: for left in 0..items.len() {
                        for right in (left + 1)..items.len() {
                            if json_values_equal(&items[left], &items[right]) {
                                self.push_error(
                                    errors,
                                    index,
                                    path,
                                    "uniqueItems",
                                    format!(
                                        "array items at positions {left} and {right} are equal"
                                    ),
                                );
                                duplicate_found = true;
                                break 'outer;
                            }
                        }
                    }
                    let _ = duplicate_found;
                }
                match &node.items {
                    Some(ItemsSchema::Single(subschema)) => {
                        for (position, item) in items.iter().enumerate() {
                            let item_path = format!("{path}/{position}");
                            self.validate(subschema, item, &item_path, index, errors, depth + 1);
                        }
                    }
                    Some(ItemsSchema::Tuple(subschemas)) => {
                        for (position, item) in items.iter().enumerate() {
                            let item_path = format!("{path}/{position}");
                            if let Some(subschema) = subschemas.get(position) {
                                self.validate(
                                    subschema,
                                    item,
                                    &item_path,
                                    index,
                                    errors,
                                    depth + 1,
                                );
                            } else if let Some(additional) = &node.additional_items {
                                if additional.is_false() {
                                    self.push_error(
                                        errors,
                                        index,
                                        &item_path,
                                        "additionalItems",
                                        "additional array item is not allowed".to_string(),
                                    );
                                } else {
                                    self.validate(
                                        additional,
                                        item,
                                        &item_path,
                                        index,
                                        errors,
                                        depth + 1,
                                    );
                                }
                            }
                        }
                    }
                    None => {}
                }
            }
            Value::Object(object) => {
                for required in &node.required {
                    if !object.contains_key(required) {
                        let required_path = format!("{path}/{}", escape_pointer_segment(required));
                        self.push_error(
                            errors,
                            index,
                            &required_path,
                            "required",
                            format!("missing required property '{required}'"),
                        );
                    }
                }
                let defined_names: BTreeSet<&str> = node
                    .properties
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect();
                for (name, subschema) in &node.properties {
                    if let Some(property_value) = object.get(name) {
                        let property_path = format!("{path}/{}", escape_pointer_segment(name));
                        self.validate(
                            subschema,
                            property_value,
                            &property_path,
                            index,
                            errors,
                            depth + 1,
                        );
                    }
                }
                if let Some(additional) = &node.additional_properties {
                    let additional_names: BTreeSet<&String> = object
                        .keys()
                        .filter(|name| !defined_names.contains(name.as_str()))
                        .collect();
                    for name in additional_names {
                        let property_path = format!("{path}/{}", escape_pointer_segment(name));
                        let property_value = &object[name];
                        if additional.is_false() {
                            self.push_error(
                                errors,
                                index,
                                &property_path,
                                "additionalProperties",
                                format!("additional property '{name}' is not allowed"),
                            );
                        } else {
                            self.validate(
                                additional,
                                property_value,
                                &property_path,
                                index,
                                errors,
                                depth + 1,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn value_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
        Value::Number(number) => {
            if JsonType::Integer.matches(value) {
                "integer"
            } else if number.is_f64() {
                "number"
            } else {
                "integer"
            }
        }
    }
}

fn validate_records(schema: &Value, records: &[Value]) -> Result<ValidationReport> {
    let (schemas, warnings) = compile_schema(schema)?;
    let validator = Validator { schemas: &schemas };
    let mut errors = Vec::new();
    for (index, record) in records.iter().enumerate() {
        validator.validate(&schemas.root, record, "", index, &mut errors, 0);
    }
    Ok(ValidationReport {
        records: records.len(),
        errors,
        warnings,
    })
}

fn validation_report_json(
    input_label: &str,
    format: SourceFormat,
    schema_label: &str,
    report: &ValidationReport,
) -> Value {
    json!({
        "input": input_label,
        "format": format.as_str(),
        "schema": schema_label,
        "valid": report.valid(),
        "records": report.records,
        "errors": report.errors.iter().map(ValidationError::to_json).collect::<Vec<_>>(),
        "warnings": report.warnings,
    })
}

fn run_validate_command(args: &DataValidateArgs, ctx: &Context) -> Result<()> {
    if args.schema == Path::new("-") {
        bail!("--schema must be a file path (stdin is used for the input)");
    }
    let schema_label = args.schema.display().to_string();
    let schema_text = fs::read_to_string(&args.schema)
        .with_context(|| format!("failed to read schema {schema_label}"))?;
    let schema: Value = serde_json::from_str(&schema_text)
        .with_context(|| format!("parse schema {schema_label}"))?;

    let (input_label, input_text) = read_input_text(&args.input)?;
    let (records, format, mut warnings) = load_validation_records(&input_text, &args.input)
        .with_context(|| format!("load {input_label}"))?;
    let mut report = validate_records(&schema, &records)
        .with_context(|| format!("validate {input_label} against {schema_label}"))?;
    warnings.extend(report.warnings);
    report.warnings = warnings;

    let report_value = validation_report_json(&input_label, format, &schema_label, &report);
    let error_summary = format!(
        "validation failed: {} error(s) in {} record(s)",
        report.errors.len(),
        report.records
    );
    if ctx.json {
        let envelope_errors = if report.valid() {
            Vec::new()
        } else {
            vec![error_summary.clone()]
        };
        emit_json(
            &report_value,
            report.valid(),
            &report.warnings,
            &envelope_errors,
        );
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&report_value).context("serialize validation report")?
        );
    }
    if !report.valid() {
        bail!(error_summary);
    }
    Ok(())
}

// Tests are appended below.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_ctx, tmpdir};
    use serde_json::{json, Map, Value};
    use std::fs;
    use std::path::Path;

    fn csv_dataset(text: &str) -> Dataset {
        load_dataset(text, SourceFormat::Csv).expect("parse CSV fixture")
    }

    fn json_dataset(text: &str) -> Dataset {
        load_dataset(text, SourceFormat::Json).expect("parse JSON fixture")
    }

    fn row(value: Value) -> Map<String, Value> {
        value.as_object().expect("row object").clone()
    }

    fn rows(result: &QueryResult) -> Value {
        Value::Array(result.rows.iter().cloned().map(Value::Object).collect())
    }

    fn error_chain(error: &anyhow::Error) -> String {
        format!("{error:#}")
    }

    // ------------------------------------------------------------------
    // query
    // ------------------------------------------------------------------

    #[test]
    fn query_csv_aggregates_and_columns() {
        let data = csv_dataset("id,name,amount\n1,Alice,10\n2,Bob,5\n");
        let result = run_query(
            &data,
            "SELECT id, name, amount FROM data ORDER BY id",
            "data",
            100,
            5_000,
        )
        .unwrap();
        assert_eq!(result.columns, vec!["id", "name", "amount"]);
        assert_eq!(
            rows(&result),
            json!([
                {"id": 1, "name": "Alice", "amount": 10},
                {"id": 2, "name": "Bob", "amount": 5}
            ])
        );
        assert!(!result.truncated);

        let aggregated = run_query(
            &data,
            "WITH totals AS (SELECT name, SUM(amount) AS total FROM data GROUP BY name) \
             SELECT name, total FROM totals ORDER BY total DESC",
            "data",
            100,
            5_000,
        )
        .unwrap();
        assert_eq!(aggregated.columns, vec!["name", "total"]);
        assert_eq!(
            rows(&aggregated),
            json!([
                {"name": "Alice", "total": 10},
                {"name": "Bob", "total": 5}
            ])
        );
    }

    #[test]
    fn query_exposes_stem_and_data_alias() {
        let data = csv_dataset("category,amount\nbooks,10\nfood,5\nbooks,20\n");
        let by_stem = run_query(
            &data,
            "SELECT COUNT(*) AS n, SUM(amount) AS total FROM sales_2024",
            "sales_2024",
            100,
            5_000,
        )
        .unwrap();
        assert_eq!(rows(&by_stem), json!([{"n": 3, "total": 35}]));

        let by_alias = run_query(
            &data,
            "SELECT category, SUM(amount) AS total FROM data GROUP BY category ORDER BY category",
            "sales_2024",
            100,
            5_000,
        )
        .unwrap();
        assert_eq!(
            rows(&by_alias),
            json!([
                {"category": "books", "total": 30},
                {"category": "food", "total": 5}
            ])
        );
    }

    #[test]
    fn query_json_union_keys_and_nested_values() {
        let data = json_dataset(
            r#"[{"name":"a","amount":10,"meta":{"x":1}},
                {"name":"b","amount":5,"note":"ok"}]"#,
        );
        for column in ["amount", "meta", "name", "note"] {
            assert!(data.columns.iter().any(|name| name == column), "{column}");
        }
        assert_eq!(data.columns.len(), 4);

        let result = run_query(
            &data,
            "SELECT name, amount, note, meta FROM data ORDER BY name",
            "data",
            50,
            5_000,
        )
        .unwrap();
        let value = rows(&result);
        assert_eq!(
            value[0],
            json!({"name":"a","amount":10,"note":null,"meta":"{\"x\":1}"})
        );
        assert_eq!(
            value[1],
            json!({"name":"b","amount":5,"note":"ok","meta":null})
        );
    }

    #[test]
    fn query_jsonl_input() {
        let data = load_dataset(
            "{\"id\":1,\"name\":\"a\"}\n{\"id\":2,\"name\":\"b\"}\n",
            SourceFormat::Jsonl,
        )
        .unwrap();
        let result = run_query(
            &data,
            "SELECT COUNT(*) AS n, MAX(id) AS max_id FROM data",
            "data",
            0,
            5_000,
        )
        .unwrap();
        assert_eq!(rows(&result), json!([{"n": 2, "max_id": 2}]));
    }

    #[test]
    fn query_quotes_arbitrary_identifiers() {
        let data = csv_dataset("weird name,select\nx,y\n");
        let result = run_query(
            &data,
            "SELECT \"weird name\" AS label, \"select\" AS kw FROM data",
            "data",
            10,
            5_000,
        )
        .unwrap();
        assert_eq!(result.columns, vec!["label", "kw"]);
        assert_eq!(rows(&result), json!([{"label": "x", "kw": "y"}]));
    }

    #[test]
    fn query_rejects_writes_pragmas_and_multiple_statements() {
        let data = csv_dataset("id\n1\n");
        assert!(run_query(&data, "SELECT id FROM data;", "data", 10, 5_000).is_ok());

        let rejected = [
            "DELETE FROM data",
            "INSERT INTO data VALUES (2)",
            "UPDATE data SET id = 2",
            "CREATE TABLE x(a INTEGER)",
            "DROP TABLE data",
            "PRAGMA table_info(data)",
            "ATTACH DATABASE ':memory:' AS other",
            "EXPLAIN SELECT 1",
            "SELECT 1; SELECT 2",
            "SELECT id FROM data; DROP TABLE data",
            "SELECT id FROM data; UPDATE data SET id = 9",
            "WITH x AS (SELECT 1) DELETE FROM data",
            "SELECT load_extension('evil')",
        ];
        for sql in rejected {
            let result = run_query(&data, sql, "data", 10, 5_000);
            assert!(result.is_err(), "SQL should be rejected: {sql}");
        }
    }

    #[test]
    fn query_invalid_sql_returns_error() {
        let data = csv_dataset("id\n1\n");
        let err = run_query(&data, "SELECT missing_column FROM data", "data", 10, 5_000)
            .expect_err("invalid SQL must fail");
        assert!(!err.to_string().is_empty());
        let err = run_query(&data, "NOT SQL AT ALL", "data", 10, 5_000)
            .expect_err("non-SELECT SQL must fail");
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn query_row_limit_truncates_and_zero_is_unlimited() {
        let data = csv_dataset("id\n1\n2\n3\n");
        let limited =
            run_query(&data, "SELECT id FROM data ORDER BY id", "data", 2, 5_000).unwrap();
        assert_eq!(limited.rows.len(), 2);
        assert!(limited.truncated);
        let unlimited =
            run_query(&data, "SELECT id FROM data ORDER BY id", "data", 0, 5_000).unwrap();
        assert_eq!(unlimited.rows.len(), 3);
        assert!(!unlimited.truncated);
    }

    #[test]
    fn query_output_formats() {
        let result = QueryResult {
            columns: vec!["name".to_string(), "amount".to_string()],
            rows: vec![
                row(json!({"name": "Alice", "amount": 10})),
                row(json!({"name": "Bob", "amount": 5})),
            ],
            truncated: false,
        };

        let json_output = render_query_result(QueryFormat::Json, &result).unwrap();
        let parsed: Value = serde_json::from_str(&json_output).unwrap();
        assert_eq!(
            parsed,
            json!([{"name": "Alice", "amount": 10}, {"name": "Bob", "amount": 5}])
        );

        let jsonl_output = render_query_result(QueryFormat::Jsonl, &result).unwrap();
        let lines: Vec<&str> = jsonl_output.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in lines {
            serde_json::from_str::<Value>(line).unwrap();
        }

        let csv_output = render_query_result(QueryFormat::Csv, &result).unwrap();
        assert_eq!(csv_output, "name,amount\nAlice,10\nBob,5\n");

        let table_output = render_query_result(QueryFormat::Table, &result).unwrap();
        for needle in ["name", "amount", "Alice", "Bob"] {
            assert!(table_output.contains(needle), "table missing {needle}");
        }
    }

    #[test]
    fn table_names_are_sanitized() {
        assert_eq!(
            sanitize_table_name(Path::new("sales-2024.csv")),
            "sales_2024"
        );
        assert_eq!(sanitize_table_name(Path::new("2024.csv")), "t_2024");
        assert_eq!(sanitize_table_name(Path::new("select.csv")), "t_select");
        assert_eq!(sanitize_table_name(Path::new("-")), "data");
    }

    // ------------------------------------------------------------------
    // diff
    // ------------------------------------------------------------------

    #[test]
    fn diff_reports_added_removed_and_changed_rows() {
        let old = csv_dataset("id,name,color\n1,Alice,red\n2,Bob,blue\n3,Carol,green\n");
        let new = csv_dataset("id,name,color\n1,Alice,red\n2,Bob,green\n4,Dan,yellow\n");
        let report = diff_datasets(&old, &new, Some("id")).unwrap();

        assert_eq!(report["summary"]["old_rows"], json!(3));
        assert_eq!(report["summary"]["new_rows"], json!(3));
        assert_eq!(report["summary"]["added"], json!(1));
        assert_eq!(report["summary"]["removed"], json!(1));
        assert_eq!(report["summary"]["changed"], json!(1));
        assert_eq!(report["summary"]["unchanged"], json!(1));
        assert_eq!(report["summary"]["mode"], json!("keyed"));
        assert_eq!(report["summary"]["key"], json!(["id"]));

        assert_eq!(
            report["added"],
            json!([{"id": "4", "name": "Dan", "color": "yellow"}])
        );
        assert_eq!(
            report["removed"],
            json!([{"id": "3", "name": "Carol", "color": "green"}])
        );
        assert_eq!(
            report["changed"],
            json!([{
                "key": {"id": "2"},
                "changes": {"color": {"old": "blue", "new": "green"}}
            }])
        );
    }

    #[test]
    fn diff_supports_composite_keys() {
        let old = csv_dataset("region,id,amount\nnorth,1,10\nsouth,1,20\n");
        let new = csv_dataset("region,id,amount\nnorth,1,11\nsouth,2,5\n");
        let report = diff_datasets(&old, &new, Some("region,id")).unwrap();

        assert_eq!(report["summary"]["key"], json!(["region", "id"]));
        assert_eq!(
            report["added"],
            json!([{"region": "south", "id": "2", "amount": "5"}])
        );
        assert_eq!(
            report["removed"],
            json!([{"region": "south", "id": "1", "amount": "20"}])
        );
        assert_eq!(
            report["changed"],
            json!([{
                "key": {"region": "north", "id": "1"},
                "changes": {"amount": {"old": "10", "new": "11"}}
            }])
        );
    }

    #[test]
    fn diff_duplicate_keys_are_rejected() {
        let old = csv_dataset("id,name\n1,Alice\n1,Alice\n");
        let new = csv_dataset("id,name\n1,Alice\n");
        let err = diff_datasets(&old, &new, Some("id")).expect_err("duplicate keys must fail");
        let message = err.to_string();
        assert!(message.contains("duplicate key in old data"), "{message}");
        assert!(message.contains("records 1 and 2"), "{message}");
        assert!(message.contains("--key with more columns"), "{message}");
    }

    #[test]
    fn diff_missing_key_column_is_rejected() {
        let old = csv_dataset("id,name\n1,Alice\n");
        let new = csv_dataset("id,full_name\n1,Alice\n");
        let err =
            diff_datasets(&old, &new, Some("name")).expect_err("missing key must be rejected");
        let message = err.to_string();
        assert!(
            message.contains("not present in old data")
                || message.contains("not present in new data")
        );
    }

    #[test]
    fn diff_without_key_compares_rows_positionally() {
        let old = csv_dataset("id,name\n1,Alice\n2,Bob\n");
        let new = csv_dataset("id,name\n1,Alice\n3,Carol\n4,Dan\n");
        let report = diff_datasets(&old, &new, None).unwrap();
        assert_eq!(report["summary"]["mode"], json!("positional"));
        assert_eq!(report["summary"]["key"], Value::Null);
        assert_eq!(report["summary"]["added"], json!(1));
        assert_eq!(report["summary"]["removed"], json!(0));
        assert_eq!(report["summary"]["changed"], json!(1));
        assert_eq!(report["added"], json!([{"id": "4", "name": "Dan"}]));
        assert_eq!(
            report["changed"],
            json!([{
                "key": {"index": 1},
                "changes": {
                    "id": {"old": "2", "new": "3"},
                    "name": {"old": "Bob", "new": "Carol"}
                }
            }])
        );
    }

    #[test]
    fn diff_treats_numeric_representations_as_equal() {
        let old = csv_dataset("id,amount\n1,12\n");
        let new = json_dataset(r#"[{"id":1,"amount":12.0}]"#);
        let report = diff_datasets(&old, &new, Some("id")).unwrap();
        assert_eq!(report["summary"]["changed"], json!(0));
        assert_eq!(report["summary"]["unchanged"], json!(1));
        assert_eq!(report["changed"], json!([]));
    }

    // ------------------------------------------------------------------
    // validate
    // ------------------------------------------------------------------

    #[test]
    fn validate_checks_core_json_schema_subset() {
        let schema = json!({
            "type": "object",
            "required": ["id", "name", "status"],
            "additionalProperties": false,
            "$defs": {
                "meta": {
                    "type": "object",
                    "properties": {"score": {"type": "number", "maximum": 10}},
                    "additionalProperties": false
                }
            },
            "properties": {
                "id": {"type": "integer", "minimum": 1},
                "name": {"type": "string", "minLength": 2, "pattern": "^[A-Z]"},
                "status": {"enum": ["new", "done"]},
                "tags": {
                    "type": "array",
                    "items": {"type": "string"},
                    "uniqueItems": true
                },
                "meta": {"$ref": "#/$defs/meta"}
            }
        });
        let records = vec![
            json!({"id": 1, "name": "Alice", "status": "new", "tags": ["a"], "meta": {"score": 5}}),
            json!({
                "id": "one",
                "name": "alice",
                "status": "pending",
                "tags": ["x", "x"],
                "meta": {"score": 20, "extra": true},
                "extra_root": 1
            }),
            json!({"name": "Bob"}),
            json!({"id": 0, "name": "Ann", "status": "done"}),
            json!({"id": 1, "name": "A", "status": "new"}),
        ];

        let report = validate_records(&schema, &records).unwrap();
        assert_eq!(report.records, 5);
        assert!(!report.valid());
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);

        let errors_at = |index: usize| -> Vec<&ValidationError> {
            report
                .errors
                .iter()
                .filter(|error| error.index == index)
                .collect()
        };
        assert!(errors_at(0).is_empty(), "{:?}", errors_at(0));
        assert_eq!(errors_at(1).len(), 7, "{:?}", errors_at(1));
        for (keyword, path) in [
            ("type", "/id"),
            ("pattern", "/name"),
            ("enum", "/status"),
            ("uniqueItems", "/tags"),
            ("maximum", "/meta/score"),
            ("additionalProperties", "/extra_root"),
            ("additionalProperties", "/meta/extra"),
        ] {
            assert!(
                errors_at(1)
                    .iter()
                    .any(|error| error.keyword == keyword && error.path == path),
                "missing {keyword} at {path}: {:?}",
                errors_at(1)
            );
        }
        assert_eq!(errors_at(2).len(), 2, "{:?}", errors_at(2));
        assert!(errors_at(2)
            .iter()
            .any(|error| error.keyword == "required" && error.path == "/id"));
        assert!(errors_at(2)
            .iter()
            .any(|error| error.keyword == "required" && error.path == "/status"));
        assert_eq!(errors_at(3).len(), 1, "{:?}", errors_at(3));
        assert_eq!(errors_at(3)[0].keyword, "minimum");
        assert_eq!(errors_at(3)[0].path, "/id");
        assert_eq!(errors_at(4).len(), 1, "{:?}", errors_at(4));
        assert_eq!(errors_at(4)[0].keyword, "minLength");
        assert_eq!(errors_at(4)[0].path, "/name");

        let value =
            validation_report_json("records.json", SourceFormat::Json, "schema.json", &report);
        assert_eq!(value["valid"], json!(false));
        assert_eq!(value["records"], json!(5));
        assert_eq!(
            value["errors"].as_array().unwrap().len(),
            report.errors.len()
        );
    }

    #[test]
    fn validate_supports_local_definitions_ref_and_array_items() {
        let schema = json!({
            "type": "object",
            "properties": {
                "n": {"$ref": "#/definitions/positive"},
                "tags": {"type": "array", "items": {"type": "string"}}
            },
            "definitions": {
                "positive": {"type": "integer", "minimum": 1}
            }
        });
        let records = vec![
            json!({"n": 2, "tags": ["a", "b"]}),
            json!({"n": 0, "tags": ["a", 2]}),
            json!({"n": "2"}),
        ];
        let report = validate_records(&schema, &records).unwrap();
        assert_eq!(report.errors.len(), 3, "{:?}", report.errors);
        assert!(report
            .errors
            .iter()
            .any(|error| error.index == 1 && error.keyword == "minimum" && error.path == "/n"));
        assert!(report
            .errors
            .iter()
            .any(|error| error.index == 1 && error.keyword == "type" && error.path == "/tags/1"));
        assert!(report
            .errors
            .iter()
            .any(|error| error.index == 2 && error.keyword == "type" && error.path == "/n"));
    }

    #[test]
    fn validate_rejects_remote_refs_and_invalid_patterns() {
        let err = validate_records(
            &json!({"$ref": "https://example.com/schema.json"}),
            &[json!({})],
        )
        .expect_err("remote $ref must be rejected");
        let message = error_chain(&err);
        assert!(message.contains("remote or relative $ref"), "{message}");

        let err = validate_records(&json!({"type": "string", "pattern": "("}), &[json!("x")])
            .expect_err("invalid regex must be rejected");
        let message = error_chain(&err);
        assert!(message.contains("invalid 'pattern' regex"), "{message}");
    }

    #[test]
    fn validate_warns_about_unsupported_keywords_and_formats() {
        let schema = json!({
            "type": "object",
            "x-custom": true,
            "properties": {"host": {"type": "string", "format": "hostname"}}
        });
        let report = validate_records(&schema, &[json!({"host": "example.com"})]).unwrap();
        assert!(report.valid());
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("x-custom")),
            "{:?}",
            report.warnings
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("hostname")),
            "{:?}",
            report.warnings
        );
    }

    #[test]
    fn validate_csv_records_are_strings_without_coercion() {
        let (records, format, warnings) =
            load_validation_records("id,name\n1,Alice\n", Path::new("people.csv")).unwrap();
        assert_eq!(format.as_str(), "csv");
        assert_eq!(records, vec![json!({"id": "1", "name": "Alice"})]);
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("CSV/TSV cells are validated as strings")),
            "{:?}",
            warnings
        );

        let strings_schema = json!({
            "type": "object",
            "required": ["id", "name"],
            "properties": {
                "id": {"type": "string"},
                "name": {"type": "string"}
            }
        });
        assert!(validate_records(&strings_schema, &records).unwrap().valid());

        let integer_schema = json!({
            "type": "object",
            "properties": {"id": {"type": "integer"}}
        });
        let report = validate_records(&integer_schema, &records).unwrap();
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].keyword, "type");
        assert_eq!(report.errors[0].path, "/id");
    }

    #[test]
    fn validate_loads_jsonl_records() {
        let (records, format, _warnings) =
            load_validation_records("{\"id\":1}\n{\"id\":2}\n", Path::new("rows.jsonl")).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1], json!({"id": 2}));
        assert_eq!(format.as_str(), "jsonl");
    }

    #[test]
    fn validate_command_fails_invalid_input_after_reporting() {
        let dir = tmpdir("data-validate-command");
        let schema_path = dir.join("schema.json");
        let valid_path = dir.join("valid.json");
        let invalid_path = dir.join("invalid.json");
        fs::write(
            &schema_path,
            r#"{"type":"object","required":["name"],"properties":{"name":{"type":"string"}}}"#,
        )
        .unwrap();
        fs::write(&valid_path, r#"[{"name":"Ada"}]"#).unwrap();
        fs::write(&invalid_path, r#"[{"name":42}]"#).unwrap();

        let valid_args = DataValidateArgs {
            input: valid_path,
            schema: schema_path.clone(),
        };
        run_validate_command(&valid_args, &test_ctx()).unwrap();

        let invalid_args = DataValidateArgs {
            input: invalid_path,
            schema: schema_path,
        };
        let err = run_validate_command(&invalid_args, &test_ctx())
            .expect_err("invalid records must produce an error");
        assert!(
            err.to_string()
                .contains("validation failed: 1 error(s) in 1 record(s)"),
            "unexpected error: {err:#}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
