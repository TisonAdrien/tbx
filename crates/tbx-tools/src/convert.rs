use anyhow::{anyhow, bail, Context as _};
use clap::{Args, ValueEnum};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use tbx_core::{json_ok, Context, Tool};

/// Supported data formats.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
    #[value(alias = "yml")]
    Yaml,
    Csv,
    Toml,
}

impl Format {
    fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Yaml => "yaml",
            Self::Csv => "csv",
            Self::Toml => "toml",
        }
    }
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Convert a document between JSON, YAML, CSV, and TOML.
#[derive(Args, Debug, Clone)]
pub struct ConvertArgs {
    /// Input file (omit or use - to read from stdin).
    pub input: Option<PathBuf>,

    /// Input format (detected from the file extension when omitted).
    #[arg(long, value_enum, ignore_case = true)]
    pub from: Option<Format>,

    /// Output format (detected from --output extension when omitted).
    #[arg(short = 't', long, value_enum, ignore_case = true)]
    pub to: Option<Format>,

    /// Write the converted document to this file instead of stdout.
    #[arg(short = 'o', long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Table key used to wrap a top-level array for TOML output.
    #[arg(long, default_value = "items", value_name = "KEY")]
    pub root: String,

    /// Actually write the output file (otherwise preview only).
    #[arg(long)]
    pub apply: bool,
}

/// Convert tool implementation.
#[derive(Debug, Clone)]
pub struct ConvertTool {
    pub args: ConvertArgs,
}

impl Tool for ConvertTool {
    fn name(&self) -> &'static str {
        "convert"
    }

    fn description(&self) -> &'static str {
        "Convert between JSON, YAML, CSV, and TOML"
    }

    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        let input_is_stdin = match self.args.input.as_deref() {
            None => true,
            Some(path) => path == Path::new("-"),
        };
        let output_is_stdout = self.args.output.as_deref() == Some(Path::new("-"));
        let output_path = self
            .args
            .output
            .as_deref()
            .filter(|path| *path != Path::new("-"));

        let from = match self.args.from {
            Some(format) => format,
            None if input_is_stdin => {
                bail!("--from is required when reading from stdin")
            }
            None => {
                let input = self.args.input.as_deref().expect("non-stdin input");
                detect_format(input).ok_or_else(|| {
                    anyhow!(
                        "cannot detect input format from {} (use --from)",
                        input.display()
                    )
                })?
            }
        };

        let to = match self.args.to {
            Some(format) => format,
            None => output_path.and_then(detect_format).ok_or_else(|| {
                anyhow!(
                    "--to is required (or use --output with a .json/.yaml/.toml/.csv extension)"
                )
            })?,
        };

        let (input_label, input_text) = if input_is_stdin {
            let mut text = String::new();
            io::stdin()
                .read_to_string(&mut text)
                .context("failed to read stdin")?;
            ("-".to_string(), text)
        } else {
            let path = self.args.input.as_deref().expect("non-stdin input");
            let text = fs::read_to_string(path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            (path.display().to_string(), text)
        };

        let converted = convert_text(&input_text, from, to, &self.args.root)?;
        let bytes = converted.len();
        let apply = self.args.apply && !ctx.dry_run;

        if let Some(path) = output_path {
            if apply {
                fs::write(path, converted.as_bytes())
                    .with_context(|| format!("failed to write {}", path.display()))?;
            }
        }

        let output_label = if output_is_stdout {
            Some("-".to_string())
        } else {
            output_path.map(|path| path.display().to_string())
        };
        let status = match (output_path.is_some(), apply) {
            (true, true) => "written",
            (true, false) => "preview",
            (false, _) => "converted",
        };

        if ctx.json {
            json_ok(&report_json(
                &input_label,
                output_label.as_deref(),
                from,
                to,
                status,
                bytes,
            ));
        } else if let Some(path) = output_path {
            if apply {
                ctx.say(&format!(
                    "Wrote {bytes} bytes to {} ({} -> {})",
                    path.display(),
                    from,
                    to
                ));
            } else if self.args.apply {
                ctx.say(
                    "Preview only: --apply is ignored because --dry-run is active; no file was written.",
                );
            } else {
                ctx.say(&format!(
                    "Preview: would write {bytes} bytes to {} (use --apply)",
                    path.display()
                ));
                ctx.detail(&format!("{} -> {}", from, to));
            }
        } else {
            let mut stdout = io::stdout().lock();
            stdout
                .write_all(converted.as_bytes())
                .context("failed to write to stdout")?;
            stdout.flush().context("failed to flush stdout")?;
        }

        Ok(())
    }
}

fn detect_format(path: &Path) -> Option<Format> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "json" => Some(Format::Json),
        "yaml" | "yml" => Some(Format::Yaml),
        "csv" => Some(Format::Csv),
        "toml" => Some(Format::Toml),
        _ => None,
    }
}

fn convert_text(input: &str, from: Format, to: Format, root: &str) -> anyhow::Result<String> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let value = parse_value(input, from)?;
    serialize_value(&value, to, root)
}

fn parse_value(input: &str, format: Format) -> anyhow::Result<Value> {
    match format {
        Format::Json => serde_json::from_str(input).context("invalid JSON input"),
        Format::Yaml => {
            let value: serde_yaml::Value =
                serde_yaml::from_str(input).context("invalid YAML input")?;
            yaml_to_json(value)
        }
        Format::Csv => csv_to_json(input),
        Format::Toml => {
            let value: toml::Value = toml::from_str(input).context("invalid TOML input")?;
            toml_to_json(value)
        }
    }
}

fn serialize_value(value: &Value, format: Format, root: &str) -> anyhow::Result<String> {
    let output = match format {
        Format::Json => serde_json::to_string_pretty(value).context("failed to serialize JSON")?,
        Format::Yaml => serde_yaml::to_string(value).context("failed to serialize YAML")?,
        Format::Csv => json_to_csv(value)?,
        Format::Toml => json_to_toml_output(value, root)?,
    };
    Ok(ensure_trailing_newline(output))
}

fn ensure_trailing_newline(mut output: String) -> String {
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output
}

fn yaml_to_json(value: serde_yaml::Value) -> anyhow::Result<Value> {
    use serde_yaml::Value as Yaml;

    Ok(match value {
        Yaml::Null => Value::Null,
        Yaml::Bool(value) => Value::Bool(value),
        Yaml::Number(number) => {
            if let Some(value) = number.as_i64() {
                Value::from(value)
            } else if let Some(value) = number.as_u64() {
                Value::from(value)
            } else if let Some(value) = number.as_f64() {
                serde_json::Number::from_f64(value)
                    .map(Value::Number)
                    .ok_or_else(|| anyhow!("YAML number {value} cannot be represented in JSON"))?
            } else {
                bail!("unsupported YAML number")
            }
        }
        Yaml::String(value) => Value::String(value),
        Yaml::Sequence(values) => Value::Array(
            values
                .into_iter()
                .map(yaml_to_json)
                .collect::<anyhow::Result<Vec<_>>>()?,
        ),
        Yaml::Mapping(mapping) => {
            let mut object = Map::new();
            for (key, value) in mapping {
                object.insert(yaml_key_to_string(key)?, yaml_to_json(value)?);
            }
            Value::Object(object)
        }
        Yaml::Tagged(_) => bail!("YAML tags are not supported"),
    })
}

fn yaml_key_to_string(key: serde_yaml::Value) -> anyhow::Result<String> {
    use serde_yaml::Value as Yaml;

    match key {
        Yaml::String(value) => Ok(value),
        Yaml::Bool(value) => Ok(value.to_string()),
        Yaml::Null => Ok("null".to_string()),
        Yaml::Number(number) => {
            if let Some(value) = number.as_i64() {
                Ok(value.to_string())
            } else if let Some(value) = number.as_u64() {
                Ok(value.to_string())
            } else if let Some(value) = number.as_f64() {
                Ok(value.to_string())
            } else {
                bail!("unsupported YAML mapping key")
            }
        }
        _ => bail!("YAML mapping keys must be scalars"),
    }
}

fn toml_to_json(value: toml::Value) -> anyhow::Result<Value> {
    Ok(match value {
        toml::Value::String(value) => Value::String(value),
        toml::Value::Integer(value) => Value::from(value),
        toml::Value::Float(value) => serde_json::Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| anyhow!("TOML number {value} cannot be represented in JSON"))?,
        toml::Value::Boolean(value) => Value::Bool(value),
        toml::Value::Datetime(value) => Value::String(value.to_string()),
        toml::Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(toml_to_json)
                .collect::<anyhow::Result<Vec<_>>>()?,
        ),
        toml::Value::Table(table) => Value::Object(
            table
                .into_iter()
                .map(|(key, value)| Ok((key, toml_to_json(value)?)))
                .collect::<anyhow::Result<Map<_, _>>>()?,
        ),
    })
}

fn json_to_toml(value: &Value) -> anyhow::Result<toml::Value> {
    Ok(match value {
        Value::Null => bail!("TOML does not support null values"),
        Value::Bool(value) => toml::Value::Boolean(*value),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                toml::Value::Integer(value)
            } else if let Some(value) = number.as_u64() {
                let value = i64::try_from(value)
                    .map_err(|_| anyhow!("integer {value} is too large for TOML"))?;
                toml::Value::Integer(value)
            } else if let Some(value) = number.as_f64() {
                if !value.is_finite() {
                    bail!("TOML does not support non-finite numbers");
                }
                toml::Value::Float(value)
            } else {
                bail!("unsupported number for TOML conversion")
            }
        }
        Value::String(value) => toml::Value::String(value.clone()),
        Value::Array(values) => toml::Value::Array(
            values
                .iter()
                .map(json_to_toml)
                .collect::<anyhow::Result<Vec<_>>>()?,
        ),
        Value::Object(object) => {
            let mut table = toml::Table::new();
            for (key, value) in object {
                table.insert(key.clone(), json_to_toml(value)?);
            }
            toml::Value::Table(table)
        }
    })
}

fn json_to_toml_output(value: &Value, root: &str) -> anyhow::Result<String> {
    let toml_value = match value {
        Value::Object(_) => json_to_toml(value)?,
        Value::Array(_) => {
            if root.trim().is_empty() {
                bail!("--root must not be empty when wrapping a top-level array for TOML");
            }
            let mut table = toml::Table::new();
            table.insert(root.to_string(), json_to_toml(value)?);
            toml::Value::Table(table)
        }
        _ => bail!("TOML requires a top-level object or array"),
    };

    toml::to_string_pretty(&toml_value).context("failed to serialize TOML")
}

fn csv_to_json(input: &str) -> anyhow::Result<Value> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_reader(input.as_bytes());
    let headers = reader
        .headers()
        .context("failed to read CSV headers")?
        .clone();

    if headers.is_empty() {
        return Ok(Value::Array(Vec::new()));
    }

    let mut seen = HashSet::new();
    for header in headers.iter() {
        if header.is_empty() {
            bail!("CSV header must not be empty");
        }
        if !seen.insert(header.to_string()) {
            bail!("duplicate CSV column: {header}");
        }
    }

    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record.context("failed to read CSV row")?;
        if record.len() != headers.len() {
            bail!(
                "CSV row has {} fields but header has {}",
                record.len(),
                headers.len()
            );
        }
        let mut object = Map::new();
        for (header, value) in headers.iter().zip(record.iter()) {
            object.insert(header.to_string(), Value::String(value.to_string()));
        }
        rows.push(Value::Object(object));
    }

    Ok(Value::Array(rows))
}

fn json_to_csv(value: &Value) -> anyhow::Result<String> {
    let (headers, rows) = tabular_rows(value)?;
    if headers.is_empty() {
        return Ok(String::new());
    }

    let mut writer = csv::WriterBuilder::new()
        .has_headers(false)
        .terminator(csv::Terminator::Any(b'\n'))
        .from_writer(Vec::new());
    writer
        .write_record(&headers)
        .context("failed to write CSV header")?;
    for row in rows {
        writer
            .write_record(&row)
            .context("failed to write CSV row")?;
    }
    let bytes = writer
        .into_inner()
        .map_err(|error| anyhow!("failed to finish CSV output: {error}"))?;
    String::from_utf8(bytes).context("CSV output is not valid UTF-8")
}

fn tabular_rows(value: &Value) -> anyhow::Result<(Vec<String>, Vec<Vec<String>>)> {
    match value {
        Value::Array(items) if items.is_empty() => Ok((Vec::new(), Vec::new())),
        Value::Array(items) if items.iter().all(|item| item.is_object()) => {
            let mut headers = Vec::new();
            let mut seen = HashSet::new();
            for item in items {
                let object = item.as_object().expect("checked object");
                for key in object.keys() {
                    if seen.insert(key.clone()) {
                        headers.push(key.clone());
                    }
                }
            }
            let rows = items
                .iter()
                .map(|item| {
                    let object = item.as_object().expect("checked object");
                    headers
                        .iter()
                        .map(|header| cell(object.get(header).unwrap_or(&Value::Null)))
                        .collect()
                })
                .collect();
            Ok((headers, rows))
        }
        Value::Array(items) if items.iter().all(is_scalar) => {
            let rows = items.iter().map(|item| vec![cell(item)]).collect();
            Ok((vec!["value".to_string()], rows))
        }
        Value::Array(_) => {
            bail!("CSV output requires an array of objects or an array of scalars")
        }
        Value::Object(object) => {
            let headers: Vec<String> = object.keys().cloned().collect();
            let row = headers
                .iter()
                .map(|header| cell(object.get(header).unwrap_or(&Value::Null)))
                .collect();
            Ok((headers, vec![row]))
        }
        _ => Ok((vec!["value".to_string()], vec![vec![cell(value)]])),
    }
}

fn is_scalar(value: &Value) -> bool {
    matches!(
        value,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)
    )
}

fn cell(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

fn report_json(
    input: &str,
    output: Option<&str>,
    from: Format,
    to: Format,
    status: &str,
    bytes: usize,
) -> Value {
    json!({
        "input": input,
        "output": output,
        "from": from.as_str(),
        "to": to.as_str(),
        "status": status,
        "bytes": bytes,
    })
}

#[cfg(test)]
fn report_line(
    input: &str,
    output: Option<&str>,
    from: Format,
    to: Format,
    status: &str,
    bytes: usize,
) -> String {
    report_json(input, output, from, to, status, bytes).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("tbx-convert-test-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn test_ctx() -> Context {
        Context {
            dry_run: false,
            quiet: true,
            verbose: false,
            json: false,
            continue_on_error: false,
        }
    }

    fn convert_args(
        input: Option<PathBuf>,
        from: Option<Format>,
        to: Option<Format>,
        output: Option<PathBuf>,
        apply: bool,
    ) -> ConvertArgs {
        ConvertArgs {
            input,
            from,
            to,
            output,
            root: "items".to_string(),
            apply,
        }
    }

    #[test]
    fn json_yaml_round_trip() {
        let input = r#"{"name":"Ada","tags":["rust","cli"],"meta":{"active":true,"count":3}}"#;
        let yaml = convert_text(input, Format::Json, Format::Yaml, "items").unwrap();
        let back = convert_text(&yaml, Format::Yaml, Format::Json, "items").unwrap();
        let original: Value = serde_json::from_str(input).unwrap();
        let round_tripped: Value = serde_json::from_str(&back).unwrap();
        assert_eq!(original, round_tripped);
    }

    #[test]
    fn json_csv_round_trip_stringifies_cells() {
        let input = r#"[{"name":"Ada","lang":"Rust"},{"name":"Linus","lang":"C"}]"#;
        let csv = convert_text(input, Format::Json, Format::Csv, "items").unwrap();
        assert_eq!(csv, "name,lang\nAda,Rust\nLinus,C\n");

        let back = convert_text(&csv, Format::Csv, Format::Json, "items").unwrap();
        let value: Value = serde_json::from_str(&back).unwrap();
        assert_eq!(value[0]["name"], "Ada");
        assert_eq!(value[0]["lang"], "Rust");
        assert_eq!(value[1]["name"], "Linus");
    }

    #[test]
    fn csv_scalar_array_uses_value_column() {
        let csv = convert_text(r#"["a","b"]"#, Format::Json, Format::Csv, "items").unwrap();
        assert_eq!(csv, "value\na\nb\n");
    }

    #[test]
    fn toml_object_round_trip() {
        let input = r#"{"title":"tbx","count":2,"nested":{"enabled":true}}"#;
        let toml = convert_text(input, Format::Json, Format::Toml, "items").unwrap();
        assert!(toml.contains("title = \"tbx\""));
        assert!(toml.contains("count = 2"));

        let back = convert_text(&toml, Format::Toml, Format::Json, "items").unwrap();
        let value: Value = serde_json::from_str(&back).unwrap();
        assert_eq!(value["title"], "tbx");
        assert_eq!(value["count"], 2);
        assert_eq!(value["nested"]["enabled"], true);
    }

    #[test]
    fn toml_wraps_top_level_array_under_root() {
        let input = r#"[{"name":"a"},{"name":"b"}]"#;
        let toml = convert_text(input, Format::Json, Format::Toml, "items").unwrap();
        assert!(toml.contains("[[items]]"));

        let back = convert_text(&toml, Format::Toml, Format::Json, "items").unwrap();
        let value: Value = serde_json::from_str(&back).unwrap();
        assert_eq!(value["items"][0]["name"], "a");
        assert_eq!(value["items"][1]["name"], "b");
    }

    #[test]
    fn toml_rejects_null_values() {
        let error = convert_text(r#"{"x":null}"#, Format::Json, Format::Toml, "items").unwrap_err();
        assert!(error.to_string().contains("null"));
    }

    #[test]
    fn detects_formats_from_extensions() {
        assert_eq!(detect_format(Path::new("a.JSON")), Some(Format::Json));
        assert_eq!(detect_format(Path::new("a.yml")), Some(Format::Yaml));
        assert_eq!(detect_format(Path::new("a.csv")), Some(Format::Csv));
        assert_eq!(detect_format(Path::new("a.toml")), Some(Format::Toml));
        assert_eq!(detect_format(Path::new("a.txt")), None);
    }

    #[test]
    fn preview_does_not_write_output_file() {
        let dir = tmpdir("preview");
        let input = touch(&dir, "input.json", r#"{"a":1}"#);
        let output = dir.join("out.toml");

        let args = convert_args(Some(input), None, None, Some(output.clone()), false);
        ConvertTool { args }.run(&test_ctx()).unwrap();

        assert!(!output.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_writes_output_file() {
        let dir = tmpdir("apply");
        let input = touch(&dir, "input.json", r#"{"name":"Ada"}"#);
        let output = dir.join("out.yaml");

        let args = convert_args(
            Some(input),
            Some(Format::Json),
            Some(Format::Yaml),
            Some(output.clone()),
            true,
        );
        ConvertTool { args }.run(&test_ctx()).unwrap();

        let written = fs::read_to_string(&output).unwrap();
        assert!(written.contains("name: Ada"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dry_run_overrides_apply() {
        let dir = tmpdir("dry-run");
        let input = touch(&dir, "input.json", r#"{"name":"Ada"}"#);
        let output = dir.join("out.yaml");
        let mut ctx = test_ctx();
        ctx.dry_run = true;

        let args = convert_args(
            Some(input),
            Some(Format::Json),
            Some(Format::Yaml),
            Some(output.clone()),
            true,
        );
        ConvertTool { args }.run(&ctx).unwrap();

        assert!(!output.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_report_line_is_valid_jsonl() {
        let line = report_line(
            "input.json",
            Some("out.yaml"),
            Format::Json,
            Format::Yaml,
            "written",
            42,
        );
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["input"], "input.json");
        assert_eq!(value["output"], "out.yaml");
        assert_eq!(value["from"], "json");
        assert_eq!(value["to"], "yaml");
        assert_eq!(value["status"], "written");
        assert_eq!(value["bytes"], 42);
    }
}
