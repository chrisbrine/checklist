//! Packaged skill installer, receipt integrity, and markdown link/index auditor for CL-662.

use super::{
    catalog::{CatalogSnapshot, Finding, FindingKind, repo_root, retire_to_trash},
    skill_examples::{audit_inline_and_cli_calls, audit_json_examples},
    skill_tokens::audit_skill_retry_rules,
};
use checklist_domain::identity::Digest;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const REFERENCE_INDEXES: &[&str] = &[
    "routing.md",
    "research.md",
    "tool-index.md",
    "context-reuse.md",
    "recovery.md",
    "work.md",
    "driven-sessions.md",
    "coordinate.md",
    "orchestration.md",
    "administration.md",
    "review.md",
    "recommended-practices.md",
];

/// Installed temporary home holding Claude, Codex, and Gemini packaged skills.
/// Retires cleanly into workspace Trash on Drop (never permanently deletes).
pub(crate) struct InstalledSkillHome {
    pub(crate) home: PathBuf,
    pub(crate) claude: PathBuf,
    pub(crate) codex: PathBuf,
    pub(crate) gemini: PathBuf,
}

impl Drop for InstalledSkillHome {
    fn drop(&mut self) {
        retire_to_trash(&self.home, "skill-home");
    }
}

impl InstalledSkillHome {
    pub(crate) fn install_from_repo() -> Self {
        let repo = repo_root();
        let home =
            std::env::temp_dir().join(format!("cl662-home-{}", uuid::Uuid::new_v4().simple()));
        for rel in [".claude", ".agents", ".gemini/config"] {
            fs::create_dir_all(home.join(rel)).expect("create provider home");
        }
        let script = repo.join("script/install_skill.py");
        let source = repo.join("skills/checklist");
        run_installer(&script, &source, &home, &["--apply"]);
        let status_bytes = run_installer(&script, &source, &home, &["--status", "--fail-on-drift"]);
        let status: Value = serde_json::from_slice(&status_bytes).expect("parse status json");
        assert_eq!(status["all_available_current"], true, "{status}");
        assert_eq!(status["source_manifest_valid"], true, "{status}");
        assert!(
            status["linked_references_count"].as_u64().unwrap_or(0) >= 80,
            "{status}"
        );

        Self {
            claude: home.join(".claude/skills/checklist"),
            codex: home.join(".agents/skills/checklist"),
            gemini: home.join(".gemini/config/skills/checklist"),
            home,
        }
    }
}

fn run_installer(script: &Path, source: &Path, home: &Path, mode_args: &[&str]) -> Vec<u8> {
    let mut cmd = Command::new("python3");
    cmd.args(["-B", script.to_str().unwrap()])
        .args(mode_args)
        .args([
            "--home",
            home.to_str().unwrap(),
            "--source",
            source.to_str().unwrap(),
        ]);
    let output = cmd.output().expect("run install_skill.py");
    assert!(
        output.status.success(),
        "install_skill.py {:?} failed: {}",
        mode_args,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// Audit a packaged skill directory against the live/fixture MCP catalog and retry contract.
pub(crate) fn audit_skill_package(skill_root: &Path, catalog: &CatalogSnapshot) -> Vec<Finding> {
    let mut findings = Vec::new();
    audit_receipt(skill_root, &mut findings);
    let md_files = collect_markdown_files(skill_root);
    audit_index_coverage(skill_root, &md_files, &mut findings);
    for (rel, path) in &md_files {
        let Ok(body) = fs::read_to_string(path) else {
            findings.push(Finding::new(
                FindingKind::MissingLink,
                rel,
                "read",
                "unreadable skill file",
            ));
            continue;
        };
        audit_markdown_links(skill_root, path, rel, &body, &mut findings);
        audit_json_examples(rel, &body, catalog, &mut findings);
        audit_inline_and_cli_calls(rel, &body, catalog, &mut findings);
        audit_skill_retry_rules(rel, &body, catalog, &mut findings);
    }
    findings
}

fn audit_receipt(skill_root: &Path, findings: &mut Vec<Finding>) {
    let receipt_path = skill_root.join(".checklist-skill-receipt.json");
    let Ok(raw) = fs::read_to_string(&receipt_path) else {
        findings.push(Finding::new(
            FindingKind::MissingLink,
            ".checklist-skill-receipt.json",
            "install_skill",
            "missing packaged skill receipt",
        ));
        return;
    };
    let Ok(receipt) = serde_json::from_str::<Value>(&raw) else {
        findings.push(Finding::new(
            FindingKind::MissingLink,
            ".checklist-skill-receipt.json",
            "install_skill",
            "malformed skill receipt JSON",
        ));
        return;
    };
    let Some(files) = receipt["files"].as_object() else {
        return;
    };
    for (rel, expected) in files {
        verify_receipt_entry(skill_root, rel, expected, findings);
    }
}

fn verify_receipt_entry(
    skill_root: &Path,
    rel: &str,
    expected: &Value,
    findings: &mut Vec<Finding>,
) {
    let target = skill_root.join(rel);
    let Ok(bytes) = fs::read(&target) else {
        findings.push(Finding::new(
            FindingKind::MissingLink,
            ".checklist-skill-receipt.json",
            rel,
            format!("receipt file missing from installed skill: {rel}"),
        ));
        return;
    };
    let actual = Digest::hash(&bytes).to_string();
    if expected.as_str() != Some(actual.as_str()) {
        findings.push(Finding::new(
            FindingKind::MissingLink,
            ".checklist-skill-receipt.json",
            rel,
            format!("receipt hash mismatch for {rel}"),
        ));
    }
}

fn collect_markdown_files(root: &Path) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    collect_md_recursive(root, root, &mut out);
    out
}

fn collect_md_recursive(root: &Path, dir: &Path, out: &mut BTreeMap<String, PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_md_recursive(root, &path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("md")
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.insert(rel.to_string_lossy().replace('\\', "/"), path);
        }
    }
}

fn audit_index_coverage(
    skill_root: &Path,
    md_files: &BTreeMap<String, PathBuf>,
    findings: &mut Vec<Finding>,
) {
    let Ok(mut index) = fs::read_to_string(skill_root.join("SKILL.md")) else {
        findings.push(Finding::new(
            FindingKind::MissingLink,
            "SKILL.md",
            "SKILL.md",
            "missing SKILL.md",
        ));
        return;
    };
    for name in REFERENCE_INDEXES {
        let marker = format!("references/{name}");
        if index.contains(&marker) {
            append_index_children(skill_root, &marker, &mut index);
        }
    }
    for rel in md_files.keys() {
        if rel.starts_with("references/") && !index.contains(rel.as_str()) {
            findings.push(Finding::new(
                FindingKind::MissingLink,
                "SKILL.md",
                rel,
                format!("SKILL.md index does not reach {rel}"),
            ));
        }
    }
}

fn append_index_children(skill_root: &Path, marker: &str, index: &mut String) {
    let Ok(part_text) = fs::read_to_string(skill_root.join(marker)) else {
        return;
    };
    for (_, target) in extract_markdown_links(&part_text) {
        let file_part = target.split('#').next().unwrap_or("");
        if file_part.ends_with(".md") && !file_part.contains('/') {
            index.push_str(&format!(" references/{file_part}"));
        }
    }
}

fn audit_markdown_links(
    skill_root: &Path,
    file_path: &Path,
    rel: &str,
    body: &str,
    findings: &mut Vec<Finding>,
) {
    let Ok(canon_root) = fs::canonicalize(skill_root) else {
        return;
    };
    for (line, target) in extract_markdown_links(body) {
        check_single_link(
            (skill_root, &canon_root, file_path),
            rel,
            line,
            target,
            findings,
        );
    }
}

fn check_single_link(
    (skill_root, canon_root, file_path): (&Path, &Path, &Path),
    rel: &str,
    line: usize,
    target: String,
    findings: &mut Vec<Finding>,
) {
    let (path_part, anchor) = match target.split_once('#') {
        Some((p, a)) => (p, Some(a)),
        None => (target.as_str(), None),
    };
    let dest = if path_part.is_empty() {
        file_path.to_path_buf()
    } else {
        file_path.parent().unwrap_or(skill_root).join(path_part)
    };
    let Ok(canon_dest) = fs::canonicalize(&dest) else {
        findings.push(Finding::new(
            FindingKind::MissingLink,
            rel,
            target,
            format!("line {line}: link target does not exist"),
        ));
        return;
    };
    if !canon_dest.starts_with(canon_root) {
        findings.push(Finding::new(
            FindingKind::MissingLink,
            rel,
            target,
            format!("line {line}: link escapes installed skill package"),
        ));
        return;
    }
    if let Some(frag) = anchor
        && !frag.is_empty()
        && !heading_anchors(&canon_dest).contains(frag)
    {
        let detail = format!("line {line}: missing heading anchor #{frag}");
        findings.push(Finding::new(FindingKind::MissingLink, rel, target, detail));
    }
}

fn extract_markdown_links(body: &str) -> Vec<(usize, String)> {
    let mut links = Vec::new();
    for (idx, line) in body.lines().enumerate() {
        extract_links_from_line(idx + 1, line, &mut links);
    }
    links
}

fn extract_links_from_line(line_no: usize, line: &str, out: &mut Vec<(usize, String)>) {
    let mut rest = line;
    while let Some(pos) = rest.find("](") {
        rest = &rest[pos + 2..];
        let Some(end) = rest.find(')') else {
            break;
        };
        let raw = rest[..end].trim().trim_matches(['<', '>']);
        if !raw.is_empty() && !is_external_link(raw) {
            out.push((line_no, raw.to_owned()));
        }
        rest = &rest[end + 1..];
    }
}

fn is_external_link(target: &str) -> bool {
    target.starts_with("http://")
        || target.starts_with("https://")
        || target.starts_with("mailto:")
        || target.starts_with("app:")
}

fn heading_anchors(path: &Path) -> BTreeSet<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeSet::new();
    };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('#') {
            continue;
        }
        let title = trimmed
            .trim_start_matches('#')
            .trim()
            .trim_end_matches('#')
            .trim();
        let slug = slugify_heading(title);
        let seen = counts.entry(slug.clone()).or_insert(0);
        out.insert(if *seen == 0 {
            slug
        } else {
            format!("{slug}-{}", *seen)
        });
        *seen += 1;
    }
    out
}

fn slugify_heading(title: &str) -> String {
    let mut out = String::new();
    for ch in title.chars() {
        if matches!(ch, '`' | '*' | '_' | '~') {
            continue;
        }
        if ch.is_alphanumeric() || ch == '-' {
            out.extend(ch.to_lowercase());
        } else if ch.is_whitespace() {
            out.push('-');
        }
    }
    out
}
