#!/usr/bin/env bash
# Smoke-test scripts/tbx-new-tool on a disposable fixture repository.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
scaffold="$script_dir/tbx-new-tool"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/tbx-new-tool-test.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/crates/tbx-tools/src" "$tmp/crates/tbx-cli/src" "$tmp/docs/src/tools"

cat > "$tmp/crates/tbx-tools/src/lib.rs" <<'EOF'
pub mod hash;

// tbx-new-tool:modules
EOF

cat > "$tmp/crates/tbx-cli/src/main.rs" <<'EOF'
use tbx_tools::hash::HashTool;

// tbx-new-tool:imports

enum Cmd {
    Hash,
    // tbx-new-tool:variants
}

fn main() {
    match cmd {
        // tbx-new-tool:dispatch
        Cmd::Hash => {}
    }
}
EOF

cat > "$tmp/docs/book.toml" <<'EOF'
[book]
title = "fixture"
EOF

cat > "$tmp/docs/src/SUMMARY.md" <<'EOF'
# Summary

- [Outils](tools/index.md)
<!-- tbx-new-tool:tools -->
EOF

bash "$scaffold" word-count --description "Count words in files" --root "$tmp" >/dev/null

module_file="$tmp/crates/tbx-tools/src/word_count.rs"
grep -q "pub struct WordCountArgs" "$module_file"
grep -q "pub struct WordCountTool" "$module_file"
grep -q 'fn name(&self) -> &.static str {' "$module_file"
grep -q '"word-count"' "$module_file"
grep -q 'Count words in files' "$module_file"
grep -q '\[planned\] word-count' "$module_file"
grep -q 'fn preview_reports_plan_without_apply' "$module_file"

grep -q '^pub mod word_count;$' "$tmp/crates/tbx-tools/src/lib.rs"
grep -q '^use tbx_tools::word_count::{WordCountArgs, WordCountTool};$' "$tmp/crates/tbx-cli/src/main.rs"
grep -q '    WordCount(WordCountArgs),' "$tmp/crates/tbx-cli/src/main.rs"
grep -q 'Cmd::WordCount(args) => WordCountTool { args }.run(&ctx),' "$tmp/crates/tbx-cli/src/main.rs"
grep -q -- '- \[word-count\](tools/word_count.md)' "$tmp/docs/src/SUMMARY.md"
test -f "$tmp/docs/src/tools/word_count.md"

# The scaffold refuses to overwrite an existing tool.
if bash "$scaffold" word-count --root "$tmp" >/dev/null 2>&1; then
    echo "erreur: le scaffold aurait dû refuser un outil existant" >&2
    exit 1
fi

# The scaffold rejects invalid names.
if bash "$scaffold" Bad_Name --root "$tmp" >/dev/null 2>&1; then
    echo "erreur: le scaffold aurait dû refuser un nom invalide" >&2
    exit 1
fi

# --no-docs skips the mdBook page.
bash "$scaffold" meta --description "Show file metadata" --root "$tmp" --no-docs >/dev/null
test -f "$tmp/crates/tbx-tools/src/meta.rs"
test ! -e "$tmp/docs/src/tools/meta.md"
if grep -q 'tools/meta.md' "$tmp/docs/src/SUMMARY.md"; then
    echo "erreur: --no-docs aurait dû éviter l'entrée SUMMARY" >&2
    exit 1
fi

echo "OK: tbx-new-tool scaffold tests passed"
