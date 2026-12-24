//! Audits `skills/checklist/references/recovery*.md` directly from the packaged skill
//! and validates every extracted JSON / inline call against live `tools/list` schemas.

use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

const MAX_REFERENCE_BYTES: usize = 4_096;
const RECOVERY_DOCS: &[&str] = &[
    "recovery.md",
    "recovery-claims.md",
    "recovery-coordination.md",
];
const HUB_INVARIANTS: &[&str] = &[
    "recovery.next_action",
    "reconciliation",
    "Waiting",
    "Replay identical admitted command",
    "Cooperative handoff",
    "Reasoned takeover",
    "Silence, delivery, or timeout never grants authority",
    "Verify actual writer state",
    "Preserve passing cases",
    "Omit `command_id` on new writes",
];
const SYMPTOM_HEADINGS: &[(&str, &[&str])] = &[
    (
        "recovery-claims.md",
        &[
            "Still-running writer",
            "Lost claim token",
            "Operation timeout or unknown outcome",
        ],
    ),
    (
        "recovery-coordination.md",
        &[
            "Acknowledged but unanswered request",
            "Partial review return",
            "Stale catalog",
            "Ambiguous or unregistered project",
        ],
    ),
];
const SECTION_LABELS: &[&str] = &[
    "- **First read**:",
    "- **Evidence**:",
    "- **Next action**:",
    "- **Stop/escalate**:",
    "- **Rules**:",
];

#[derive(Debug)]
pub(crate) struct PackagedCall {
    pub(crate) doc: String,
    pub(crate) tool: String,
    pub(crate) args: Map<String, Value>,
}

pub(crate) fn skill_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join("skills/checklist")
        .canonicalize()
        .expect("canonicalize skills/checklist")
}

pub(crate) fn audit_packaged_recovery_docs() -> Vec<PackagedCall> {
    let root = skill_root();
    let refs = root.join("references");
    let mut texts = BTreeMap::new();
    for &name in RECOVERY_DOCS {
        let path = refs.join(name);
        let bytes = fs::read(&path).unwrap_or_else(|e| panic!("read {name}: {e}"));
        assert!(
            bytes.len() <= MAX_REFERENCE_BYTES,
            "{name} exceeds {MAX_REFERENCE_BYTES} B ({} B)",
            bytes.len()
        );
        let text = String::from_utf8(bytes).expect("UTF-8 recovery reference");
        assert_no_private_or_secret_literals(name, &text);
        check_local_links(&root, &path, name, &text);
        texts.insert(name, text);
    }
    let hub = texts.get("recovery.md").expect("recovery.md");
    for term in HUB_INVARIANTS {
        assert!(hub.contains(term), "recovery.md missing invariant: {term}");
    }
    check_symptom_sections(hub, &texts);
    extract_all_packaged_calls(&texts)
}

fn check_symptom_sections(hub: &str, texts: &BTreeMap<&str, String>) {
    for &(file, headings) in SYMPTOM_HEADINGS {
        let body = texts.get(file).expect("part file");
        let sections = split_h2_sections(body);
        for &heading in headings {
            assert_symptom_section(hub, file, &sections, heading);
        }
    }
}

fn assert_symptom_section(
    hub: &str,
    file: &str,
    sections: &BTreeMap<String, String>,
    heading: &str,
) {
    let section = sections
        .get(heading)
        .unwrap_or_else(|| panic!("{file} missing heading ## {heading}"));
    let slug = heading_slug(heading);
    assert!(
        hub.contains(&format!("{file}#{slug}")),
        "recovery.md missing router link {file}#{slug}"
    );
    for label in SECTION_LABELS {
        assert!(
            section.contains(label),
            "{file} ## {heading} missing {label}"
        );
    }
}

fn assert_no_private_or_secret_literals(name: &str, text: &str) {
    assert!(
        !text.contains("a3854aea-b62c-4fbc-b86b-40ce4a4f0cd6"),
        "{name} must not embed live project UUID"
    );
    assert!(
        !text.contains("/evidence/"),
        "{name} must not cite concrete /evidence/ paths"
    );
    assert!(
        !contains_64_hex_token(text),
        "{name} must not embed 64-hex secret tokens"
    );
}

fn contains_64_hex_token(text: &str) -> bool {
    text.as_bytes()
        .split(|b| !b.is_ascii_hexdigit())
        .any(|run| run.len() >= 64)
}

fn check_local_links(root: &Path, file: &Path, name: &str, body: &str) {
    let dir = file.parent().expect("reference parent dir");
    for target in markdown_links(body) {
        verify_single_link(root, dir, file, name, target);
    }
}

fn verify_single_link(root: &Path, dir: &Path, file: &Path, name: &str, target: &str) {
    let mut parts = target.splitn(2, '#');
    let rel = parts.next().unwrap_or_default();
    let fragment = parts.next().filter(|s| !s.is_empty());
    let candidate = if rel.is_empty() {
        file.to_owned()
    } else {
        dir.join(rel)
    };
    let resolved = fs::canonicalize(&candidate)
        .unwrap_or_else(|e| panic!("{name}: broken link {target}: {e}"));
    assert!(
        resolved.starts_with(root),
        "{name}: link escapes skill package: {target}"
    );
    if let Some(id) = fragment {
        assert!(
            file_anchors(&resolved).contains(id),
            "{name}: missing heading anchor #{id} in {rel}"
        );
    }
}

fn extract_all_packaged_calls(texts: &BTreeMap<&str, String>) -> Vec<PackagedCall> {
    let mut out = Vec::new();
    for (&name, body) in texts {
        extract_inline_calls(name, body, &mut out);
        extract_fenced_calls(name, body, &mut out);
    }
    out
}

fn extract_inline_calls(doc: &str, body: &str, out: &mut Vec<PackagedCall>) {
    let mut rest = body;
    while let Some(pos) = rest.find("({") {
        let before = &rest[..pos];
        let tool = before
            .rsplit('`')
            .next()
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
        let after = &rest[pos + 1..];
        let Some(end) = after.find("})`") else {
            rest = after;
            continue;
        };
        if let Some(tool) = tool {
            let raw = &after[..=end];
            let val: Value =
                serde_json::from_str(raw).unwrap_or_else(|e| panic!("{doc} {tool} json: {e}"));
            let args = val.as_object().expect("inline JSON object").clone();
            out.push(PackagedCall {
                doc: doc.to_owned(),
                tool: tool.to_owned(),
                args,
            });
        }
        rest = &after[end + 3..];
    }
}

fn extract_fenced_calls(doc: &str, body: &str, out: &mut Vec<PackagedCall>) {
    let lines: Vec<&str> = body.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim() != "```json" {
            i += 1;
            continue;
        }
        let prev = (0..i)
            .rev()
            .find_map(|idx| (!lines[idx].trim().is_empty()).then_some(lines[idx]));
        let tool = prev
            .and_then(last_tool_ident)
            .unwrap_or_else(|| panic!("{doc}: fenced json at line {} missing tool name", i + 1));
        let mut raw = String::new();
        i += 1;
        while i < lines.len() && lines[i].trim() != "```" {
            raw.push_str(lines[i]);
            raw.push('\n');
            i += 1;
        }
        let val: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("{doc}: invalid fenced json for {tool}: {e}"));
        let args = val.as_object().expect("fenced JSON object").clone();
        out.push(PackagedCall {
            doc: doc.to_owned(),
            tool,
            args,
        });
        i += 1;
    }
}

pub(crate) fn validate_examples_against_live_catalog(calls: &[PackagedCall], live_tools: &[Value]) {
    let catalog: BTreeMap<&str, (&Value, bool)> = live_tools
        .iter()
        .map(|t| {
            let name = t["name"].as_str().expect("tool name");
            let ro = t["annotations"]["readOnlyHint"] == true;
            (name, (&t["inputSchema"], ro))
        })
        .collect();
    for call in calls {
        validate_packaged_call(call, &catalog);
    }
}

fn validate_packaged_call(call: &PackagedCall, catalog: &BTreeMap<&str, (&Value, bool)>) {
    let &(schema, read_only) = catalog.get(call.tool.as_str()).unwrap_or_else(|| {
        panic!(
            "{}: tool `{}` missing from live catalog",
            call.doc, call.tool
        )
    });
    let props = schema["properties"].as_object().expect("schema properties");
    for key in call.args.keys() {
        assert!(
            props.contains_key(key),
            "{}: `{}` arg `{key}` not in live schema",
            call.doc,
            call.tool
        );
        assert!(
            key != "command_id" || read_only,
            "{}: write example `{}` must omit command_id",
            call.doc,
            call.tool
        );
    }
}

fn last_tool_ident(line: &str) -> Option<String> {
    let mut parts = line.split('`');
    let _ = parts.next();
    let mut found = None;
    while let Some(span) = parts.next() {
        let candidate = span.split('(').next().unwrap_or(span);
        if candidate.contains('_')
            && candidate
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            && !matches!(
                candidate,
                "command_id" | "expected_revision" | "lock_contention" | "file_scopes"
            )
        {
            found = Some(candidate.to_owned());
        }
        if parts.next().is_none() {
            break;
        }
    }
    found
}

fn split_h2_sections(body: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut buf = String::new();
    for line in body.lines() {
        let Some(title) = line.strip_prefix("## ") else {
            append_section_line(current.is_some(), &mut buf, line);
            continue;
        };
        flush_section(&mut out, current.replace(title.trim().to_owned()), &mut buf);
    }
    flush_section(&mut out, current, &mut buf);
    out
}

fn append_section_line(active: bool, buf: &mut String, line: &str) {
    if active {
        buf.push_str(line);
        buf.push('\n');
    }
}

fn flush_section(out: &mut BTreeMap<String, String>, key: Option<String>, buf: &mut String) {
    if let Some(prev) = key {
        out.insert(prev, std::mem::take(buf));
    }
}

fn markdown_links(body: &str) -> Vec<&str> {
    body.split("](")
        .skip(1)
        .filter_map(|chunk| chunk.split(')').next())
        .map(|raw| raw.trim().trim_matches(['<', '>']))
        .filter(|raw| {
            !raw.is_empty() && !raw.starts_with("http://") && !raw.starts_with("https://")
        })
        .collect()
}

fn file_anchors(path: &Path) -> BTreeSet<String> {
    let raw = fs::read_to_string(path).unwrap_or_default();
    let mut seen_counts: BTreeMap<String, usize> = BTreeMap::new();
    raw.lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with('#'))
        .map(|line| heading_slug(line.trim_start_matches('#').trim()))
        .map(|slug| deduplicate_anchor(&mut seen_counts, slug))
        .collect()
}

fn deduplicate_anchor(seen_counts: &mut BTreeMap<String, usize>, slug: String) -> String {
    let count = seen_counts.entry(slug.clone()).or_default();
    let anchor = match *count {
        0 => slug,
        n => format!("{slug}-{n}"),
    };
    *count += 1;
    anchor
}

fn heading_slug(title: &str) -> String {
    title
        .chars()
        .filter(|ch| !matches!(ch, '`' | '*' | '_' | '~'))
        .flat_map(slug_char)
        .collect()
}

fn slug_char(ch: char) -> Vec<char> {
    if ch.is_alphanumeric() || ch == '-' {
        ch.to_lowercase().collect()
    } else if ch.is_whitespace() {
        vec!['-']
    } else {
        Vec::new()
    }
}
