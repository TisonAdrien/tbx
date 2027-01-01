//! Machine-readable description of the CLI surface.
//!
//! The manifest is generated from clap itself, so it can never drift from the
//! parser. It is intentionally deterministic (no timestamps or host details),
//! which makes it useful for caching, diffing and agent discovery.

use clap::Command;
use serde_json::{json, Value};

/// Minimal top-level command information used by the MCP server.
#[derive(Debug, Clone)]
pub struct CatalogEntry {
    pub name: String,
    pub about: String,
    pub subcommands: Vec<String>,
}

/// Build the list of top-level commands for discovery/allow-listing.
pub fn catalog(root: &Command) -> Vec<CatalogEntry> {
    root.get_subcommands()
        .filter(|sub| sub.get_name() != "help" && !sub.is_hide_set())
        .map(|sub| CatalogEntry {
            name: sub.get_name().to_string(),
            about: sub
                .get_about()
                .map(|about| about.to_string())
                .unwrap_or_default(),
            subcommands: sub
                .get_subcommands()
                .filter(|nested| nested.get_name() != "help" && !nested.is_hide_set())
                .map(|nested| nested.get_name().to_string())
                .collect(),
        })
        .collect()
}

/// Build the full `tbx schema --json` manifest.
pub fn manifest(root: &Command) -> Value {
    let mut commands = Vec::new();
    collect_commands(root, &[], &mut commands);
    json!({
        "schema": "tbx.schema.v1",
        "tool": "tbx",
        "version": env!("CARGO_PKG_VERSION"),
        "description": root
            .get_about()
            .map(|about| about.to_string())
            .unwrap_or_else(|| "Boîte à outils pour tâches répétitives".to_string()),
        "global_args": args_of(root),
        "commands": commands
    })
}

fn collect_commands(command: &Command, path: &[String], out: &mut Vec<Value>) {
    for sub in command.get_subcommands() {
        let name = sub.get_name();
        if name == "help" || sub.is_hide_set() {
            continue;
        }
        let mut next_path = path.to_vec();
        next_path.push(name.to_string());

        let args = args_of(sub);
        let long_flags = args
            .iter()
            .filter_map(|arg| arg.get("long").and_then(Value::as_str))
            .collect::<Vec<_>>();
        let subcommands = sub
            .get_subcommands()
            .filter(|nested| nested.get_name() != "help" && !nested.is_hide_set())
            .map(|nested| nested.get_name().to_string())
            .collect::<Vec<_>>();

        let mut notes: Vec<&str> = Vec::new();
        let requires_apply = long_flags.contains(&"apply");
        if requires_apply {
            notes.push("Writes require --apply; preview is the default.");
        } else if long_flags.contains(&"overwrite") {
            notes.push("Review existing outputs before overwriting.");
        }
        if long_flags.contains(&"delete") {
            notes.push("Deleting also requires --yes and --apply.");
        }
        if matches!(
            path.first().map(String::as_str),
            Some("serve") | Some("download")
        ) || next_path == ["serve"]
            || next_path == ["download"]
            || next_path == ["batch"]
            || next_path.first().map(String::as_str) == Some("batch")
            || next_path.first().map(String::as_str) == Some("mcp")
        {
            notes.push("This command has side effects or starts a server.");
        }
        if next_path == ["search", "index"] {
            notes.push("Writes the search database directly (no --apply).");
        }
        if next_path == ["search", "query"] {
            notes.push("Read-only unless --answer contacts an AI provider.");
        }
        if next_path == ["ai", "prompt"] {
            notes.push("May write the response cache unless --no-cache is used.");
        }
        if next_path == ["ai", "chat"] {
            notes.push("Persists sessions in a SQLite log.");
        }
        if next_path == ["ai", "extract"] {
            notes.push("Outputs and checkpoints require --apply.");
        }
        if next_path == ["ai", "check"] {
            notes.push("May contact the configured AI provider unless --offline.");
        }

        let destructive = long_flags.contains(&"delete")
            || long_flags.contains(&"yes")
            || next_path.last().map(String::as_str) == Some("sanitize");
        let writes = requires_apply
            || long_flags.contains(&"overwrite")
            || long_flags.contains(&"delete")
            || long_flags.contains(&"move-to")
            || long_flags.contains(&"write")
            || next_path.first().map(String::as_str) == Some("serve")
            || next_path.first().map(String::as_str) == Some("download")
            || next_path.first().map(String::as_str) == Some("batch")
            || next_path.first().map(String::as_str) == Some("mcp")
            || next_path == ["search", "index"]
            || next_path == ["ai", "prompt"]
            || next_path == ["ai", "chat"];

        let usage = {
            let mut clone = sub.clone();
            clone.render_usage().to_string()
        };

        out.push(json!({
            "path": next_path.join(" "),
            "name": name,
            "about": sub.get_about().map(|about| about.to_string()).unwrap_or_default(),
            "long_about": sub.get_long_about().map(|about| about.to_string()),
            "usage": usage,
            "args": args,
            "subcommands": subcommands,
            "safety": {
                "mutating": writes,
                "destructive": destructive,
                "requires_apply": requires_apply,
                "notes": notes
            }
        }));

        collect_commands(sub, &next_path, out);
    }
}

fn args_of(command: &Command) -> Vec<Value> {
    command
        .get_arguments()
        .filter(|arg| {
            let id = arg.get_id().as_str();
            id != "help" && id != "version" && !arg.is_hide_set()
        })
        .map(|arg| {
            let mut value = json!({
                "id": arg.get_id().as_str(),
                "long": arg.get_long(),
                "short": arg.get_short().map(|short| short.to_string()),
                "positional": arg.is_positional(),
                "required": arg.is_required_set(),
                "help": arg.get_help().map(|help| help.to_string()),
                "action": format!("{:?}", arg.get_action()),
            });
            if let Some(names) = arg.get_value_names() {
                value["value_names"] = json!(names
                    .iter()
                    .map(|name| name.to_string())
                    .collect::<Vec<_>>());
            }
            let defaults = arg
                .get_default_values()
                .iter()
                .map(|default| default.to_string_lossy().to_string())
                .collect::<Vec<_>>();
            if !defaults.is_empty() {
                value["defaults"] = json!(defaults);
            }
            value
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Cli;
    use clap::CommandFactory;

    fn find<'a>(value: &'a Value, path: &str) -> &'a Value {
        value["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["path"] == path)
            .unwrap_or_else(|| panic!("command {path} missing from schema"))
    }

    #[test]
    fn manifest_contains_nested_commands_and_args() {
        let manifest = manifest(&Cli::command());
        assert_eq!(manifest["schema"], "tbx.schema.v1");
        assert_eq!(manifest["tool"], "tbx");
        let resize = find(&manifest, "img resize");
        let longs = resize["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|arg| arg["long"].as_str())
            .collect::<Vec<_>>();
        assert!(longs.contains(&"width"));
        assert_eq!(resize["safety"]["requires_apply"], true);
        assert_eq!(find(&manifest, "rename")["safety"]["requires_apply"], true);
        assert_eq!(find(&manifest, "dedupe")["safety"]["destructive"], true);
        for path in [
            "doc to-md",
            "ai prompt",
            "ai extract",
            "doctor",
            "checksum verify",
            "pdf extract",
            "pdf ocr",
            "img similar",
            "meeting",
            "archive extract",
            "data query",
            "media fetch",
            "web screenshot",
            "mcp serve",
            "einvoice export",
            "batch run",
        ] {
            let entry = find(&manifest, path);
            assert!(!entry["usage"].as_str().unwrap_or("").is_empty(), "{path}");
        }
        let meeting_longs = find(&manifest, "meeting")["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|arg| arg["long"].as_str())
            .collect::<Vec<_>>();
        assert!(meeting_longs.contains(&"model"));
        assert!(meeting_longs.contains(&"ai-model"));
        assert_eq!(
            find(&manifest, "doc to-md")["safety"]["requires_apply"],
            true
        );
        assert_eq!(
            find(&manifest, "archive extract")["safety"]["requires_apply"],
            true
        );
        assert_eq!(
            find(&manifest, "batch run")["safety"]["requires_apply"],
            true
        );
    }

    #[test]
    fn manifest_is_deterministic() {
        let first = manifest(&Cli::command()).to_string();
        let second = manifest(&Cli::command()).to_string();
        assert_eq!(first, second);
    }

    #[test]
    fn catalog_lists_top_level_commands() {
        let names = catalog(&Cli::command())
            .into_iter()
            .map(|entry| entry.name)
            .collect::<Vec<_>>();
        for name in ["hash", "search", "img", "schema", "mcp"] {
            assert!(names.contains(&name.to_string()), "missing {name}");
        }
    }
}
