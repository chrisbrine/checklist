//! The production source of every server crate, as the CL-638 gate inventory reads it:
//! each `.rs` and `.sql` file below a crate's `src` or `migrations`, with every
//! `#[cfg(test)]` item removed. Test files, `tests` directories and build output are skipped.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::OnceLock,
};

const TEST_ITEM: &str = "#[cfg(test)]";

/// Production text by path relative to `server/crates`.
pub(super) fn files() -> &'static BTreeMap<String, String> {
    static FILES: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    FILES.get_or_init(|| {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = BTreeMap::new();
        collect(&crates, &crates, &mut files);
        files
    })
}

fn collect(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "target" || name == "tests" || name.contains("test") {
            continue;
        }
        if path.is_dir() {
            collect(root, &path, files);
            continue;
        }
        let relative = path.strip_prefix(root).unwrap().to_string_lossy();
        let production = relative.contains("/src/") || relative.contains("/migrations/");
        if production && (name.ends_with(".rs") || name.ends_with(".sql")) {
            let text = fs::read_to_string(&path).unwrap_or_default();
            files.insert(relative.into_owned(), without_test_items(&text));
        }
    }
}

/// The text without each `#[cfg(test)]` item, so code after an early test module stays.
fn without_test_items(text: &str) -> String {
    let mut kept = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(TEST_ITEM) {
        kept.push_str(&rest[..at]);
        rest = after_item(&rest[at + TEST_ITEM.len()..]);
    }
    kept.push_str(rest);
    kept
}

/// The text after one item: after its `;` when that comes before any `{`, otherwise
/// after the `}` that closes its first block.
fn after_item(text: &str) -> &str {
    let open = text.find('{').unwrap_or(text.len());
    if let Some(end) = text.find(';').filter(|end| *end < open) {
        return &text[end + 1..];
    }
    let mut depth = 0_usize;
    for (at, byte) in text.bytes().enumerate().skip(open) {
        depth = match byte {
            b'{' => depth + 1,
            b'}' if depth == 1 => return &text[at + 1..],
            b'}' => depth - 1,
            _ => depth,
        };
    }
    ""
}

/// The functions whose lines name `needle`; a line belongs to the last `fn` above it.
pub(super) fn functions_naming(text: &str, needle: &str) -> BTreeSet<String> {
    let mut current = String::new();
    let mut found = BTreeSet::new();
    for line in text.lines() {
        if let Some(name) = declared_function(line) {
            current = name.to_owned();
        }
        if line.contains(needle) {
            found.insert(current.clone());
        }
    }
    found
}

fn declared_function(line: &str) -> Option<&str> {
    let after = &line[line.find("fn ")? + 3..];
    let end = after
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(after.len());
    (end > 0).then(|| &after[..end])
}

/// The body of function `name` in `text`, through its closing brace.
pub(super) fn function_body<'a>(text: &'a str, name: &str) -> &'a str {
    let start = [format!("fn {name}("), format!("fn {name}<")]
        .iter()
        .find_map(|declaration| text.find(declaration.as_str()))
        .unwrap_or_else(|| panic!("fn {name} is not in the gate file"));
    let body = &text[start..];
    &body[..body.len() - after_item(body).len()]
}

/// The production lines below `prefix` that contain the call `call`, outside its own
/// declaration.
pub(super) fn call_lines(prefix: &str, call: &str) -> Vec<String> {
    let declaration = format!("fn {call}");
    files()
        .iter()
        .filter(|(path, _)| path.starts_with(prefix))
        .flat_map(|(path, text)| text.lines().map(move |line| (path, line)))
        .filter(|(_, line)| line.contains(call) && !line.contains(&declaration))
        .map(|(path, line)| format!("{path}: {}", line.trim()))
        .collect()
}

/// The string literals in `text`.
pub(super) fn literals(text: &str) -> impl Iterator<Item = &str> {
    text.split('"').skip(1).step_by(2)
}
