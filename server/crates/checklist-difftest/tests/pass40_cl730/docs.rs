//! Parser and static checks for `skills/checklist/references/context-reuse*.md`.

use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

pub(crate) const REF_MAX_BYTES: usize = 4_096;

#[derive(Clone, Debug)]
pub(crate) struct PackagedExample {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) tool: String,
    pub(crate) args: Value,
}

pub(crate) fn repo_root() -> PathBuf {
    let marker = Path::new("skills/checklist/references/context-reuse.md");
    let mut cursor = env::current_dir().ok();
    while let Some(dir) = cursor {
        if dir.join(marker).exists() {
            return dir;
        }
        cursor = dir.parent().map(Path::to_path_buf);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("canonical checklist repo root")
}

pub(crate) fn load_context_reuse_examples() -> Vec<PackagedExample> {
    let root = repo_root().join("skills/checklist/references");
    let mut out = Vec::new();
    for name in ["context-reuse.md", "context-reuse-examples.md"] {
        let path = root.join(name);
        let body = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {name}: {e}"));
        extract_fenced_examples(name, &body, &mut out);
    }
    assert!(
        out.len() >= 10,
        "expected >= 10 packaged JSON examples, got {}",
        out.len()
    );
    out
}

fn extract_fenced_examples(file: &str, body: &str, out: &mut Vec<PackagedExample>) {
    let lines: Vec<&str> = body.lines().collect();
    let mut idx = 0;
    while idx < lines.len() {
        if lines[idx].trim() != "```json" {
            idx += 1;
            continue;
        }
        let start = idx;
        let end = ((start + 1)..lines.len())
            .find(|&pos| lines[pos].trim() == "```")
            .unwrap_or_else(|| panic!("{file}:{}: unclosed json fence", start + 1));
        let prev = (0..start)
            .rev()
            .find_map(|pos| (!lines[pos].trim().is_empty()).then_some(lines[pos].trim()))
            .unwrap_or_else(|| panic!("{file}:{}: missing preceding tool line", start + 1));
        let tool = last_backtick_ident(prev)
            .unwrap_or_else(|| panic!("{file}:{}: no tool name on `{prev}`", start + 1));
        let raw = lines[(start + 1)..end].join("\n");
        let args: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("{file}:{}: invalid json: {e}", start + 1));
        assert!(args.is_object(), "{file}:{}: expected object", start + 1);
        out.push(PackagedExample {
            file: file.into(),
            line: start + 1,
            tool,
            args,
        });
        idx = end + 1;
    }
}

fn last_backtick_ident(line: &str) -> Option<String> {
    line.split('`')
        .skip(1)
        .step_by(2)
        .filter(|span| {
            let bytes = span.as_bytes();
            bytes.first().is_some_and(u8::is_ascii_lowercase)
                && bytes
                    .iter()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
        })
        .map(str::to_owned)
        .last()
}

pub(crate) fn find_example<'a, F>(
    examples: &'a [PackagedExample],
    tool: &str,
    label: &str,
    pred: F,
) -> &'a PackagedExample
where
    F: Fn(&Value) -> bool,
{
    examples
        .iter()
        .find(|ex| ex.tool == tool && pred(&ex.args))
        .unwrap_or_else(|| panic!("missing packaged `{tool}` example: {label}"))
}

pub(crate) fn substitute_placeholders(value: &Value, vars: &BTreeMap<&str, &str>) -> Value {
    match value {
        Value::String(text) => vars
            .get(text.as_str())
            .map_or_else(|| value.clone(), |rep| Value::String((*rep).to_owned())),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| substitute_placeholders(item, vars))
                .collect(),
        ),
        Value::Object(map) => {
            let mut next = Map::with_capacity(map.len());
            for (k, v) in map {
                next.insert(k.clone(), substitute_placeholders(v, vars));
            }
            Value::Object(next)
        }
        _ => value.clone(),
    }
}

pub(crate) fn assert_doc_budgets_links_and_rules() {
    let skill_root = repo_root().join("skills/checklist");
    let refs = skill_root.join("references");
    let rules_path = refs.join("context-reuse.md");
    let examples_path = refs.join("context-reuse-examples.md");
    for path in [&rules_path, &examples_path] {
        let meta = fs::metadata(path).unwrap_or_else(|e| panic!("stat {}: {e}", path.display()));
        let bytes = usize::try_from(meta.len()).expect("file length");
        assert!(
            bytes <= REF_MAX_BYTES,
            "{} exceeds {REF_MAX_BYTES} B budget ({bytes} B)",
            path.display()
        );
        let text = fs::read_to_string(path).expect("read markdown");
        assert_internal_links(&skill_root, path, &text);
        assert_no_private_markers(path, &text);
    }
    let rules = fs::read_to_string(&rules_path).expect("read context-reuse.md");
    assert!(rules.contains("(context-reuse-examples.md)"));
    for phrase in REQUIRED_RULES {
        assert!(
            rules.contains(phrase),
            "context-reuse.md missing required guidance: {phrase}"
        );
    }
}

fn assert_internal_links(skill_root: &Path, file: &Path, body: &str) {
    let canon_root = fs::canonicalize(skill_root).expect("canonical skill root");
    let parent = file.parent().expect("reference parent");
    let mut rest = body;
    while let Some(pos) = rest.find("](") {
        rest = &rest[pos + 2..];
        let Some(end) = rest.find(')') else {
            break;
        };
        let target = rest[..end].trim();
        rest = &rest[end + 1..];
        if target.starts_with("http://") || target.starts_with("https://") {
            continue;
        }
        let path_part = target.split('#').next().unwrap_or("");
        if path_part.is_empty() {
            continue;
        }
        let dest = fs::canonicalize(parent.join(path_part))
            .unwrap_or_else(|e| panic!("{}: broken link {target}: {e}", file.display()));
        assert!(
            dest.starts_with(&canon_root),
            "{}: link escapes package: {target}",
            file.display()
        );
    }
}

fn assert_no_private_markers(path: &Path, text: &str) {
    for forbidden in [
        "/Users/",
        "/home/",
        "BEGIN PRIVATE KEY",
        "a3854aea-b62c-4fbc-b86b-40ce4a4f0cd6",
    ] {
        assert!(
            !text.contains(forbidden),
            "{} contains private marker {forbidden:?}",
            path.display()
        );
    }
}

const REQUIRED_RULES: &[&str] = &[
    "Never reuse a version when the corresponding content is unavailable",
    "Cold starts",
    "Lost content after compaction",
    "Expired cursors",
    "Changed permissions",
    "Policy or tag changes",
    "Explicit history requests",
    "unresolved_directions",
    "pending_requests",
    "unresolved_findings",
    "relevant evidence",
    "Fallbacks for unavailable tools",
    "CURSOR_RESET",
    "ANCHOR_UNAVAILABLE",
];
