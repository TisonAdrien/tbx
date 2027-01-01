//! Uniform JSONL envelope shared by all tools.

use serde_json::{json, Value};

/// Build the uniform envelope around one event payload.
pub fn envelope(data: &Value, ok: bool, warnings: &[String], errors: &[String]) -> Value {
    json!({
        "ok": ok,
        "data": data,
        "warnings": warnings,
        "errors": errors,
    })
}

/// Emit one JSONL event inside the uniform envelope.
pub fn emit_json(data: &Value, ok: bool, warnings: &[String], errors: &[String]) {
    println!("{}", envelope(data, ok, warnings, errors));
}

/// Emit a successful JSONL event.
pub fn json_ok(data: &Value) {
    emit_json(data, true, &[], &[]);
}

/// Emit a failed JSONL event with one error message.
pub fn json_error(data: &Value, error: &str) {
    emit_json(data, false, &[], &[error.to_string()]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_has_uniform_fields() {
        let value = envelope(&json!({"value": 1}), true, &[], &[]);
        assert_eq!(value["ok"], true);
        assert_eq!(value["data"]["value"], 1);
        assert_eq!(value["warnings"], json!([]));
        assert_eq!(value["errors"], json!([]));
    }
}
