use super::tree::{tree_files, tree_hash};
use super::{attach_to_service_info, disconnected, inspect};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("checklist-skill-status-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_skill(root: &Path, body: &str, receipt_contract: Option<(&str, &str)>) {
    fs::create_dir_all(root.join("references")).unwrap();
    fs::write(
        root.join("SKILL.md"),
        format!(
            "---\nname: checklist\ndescription: fixture\n---\n{body}\n[Work](references/work.md)\n"
        ),
    )
    .unwrap();
    fs::write(root.join("references/work.md"), "# Work\n").unwrap();
    if let Some((ver, proto)) = receipt_contract {
        let files = tree_files(root).unwrap();
        let digest = tree_hash(&files);
        let receipt = json!({
            "skill": "checklist",
            "skill_version": format!("{ver}+{}", &digest[..12]),
            "skill_digest": digest,
            "tree_sha256": digest,
            "server_contract": {"server_version": ver, "mcp_protocol": proto},
            "linked_references": ["references/work.md"],
            "files": files,
        });
        fs::write(
            root.join(".checklist-skill-receipt.json"),
            receipt.to_string(),
        )
        .unwrap();
    }
}

#[test]
fn reports_missing_available_and_unavailable_gemini_without_mutating_fs() {
    let dir = TempDir::new();
    let home = dir.path().join("home");
    let source = dir.path().join("source");
    fs::create_dir_all(&home).unwrap();
    write_skill(&source, "# Checklist", None);
    let before_mode = fs::metadata(&home).unwrap().permissions().mode();

    let report = inspect(Some(&home), Some(&source), "0.1.0", "2026-07-28");
    assert_eq!(report["all_available_current"], false);
    assert_eq!(report["server_contract"]["server_version"], "0.1.0");
    assert_eq!(report["server_contract"]["mcp_protocol"], "2026-07-28");
    assert_eq!(report["hosts"]["claude"]["status"], "missing");
    assert_eq!(report["hosts"]["claude"]["route_available"], true);
    assert_eq!(report["hosts"]["codex"]["status"], "missing");
    assert_eq!(report["hosts"]["codex"]["route_available"], true);
    assert_eq!(report["hosts"]["gemini"]["status"], "unavailable");
    assert_eq!(report["hosts"]["gemini"]["route_available"], false);
    assert!(
        report["recovery_instruction"]
            .as_str()
            .unwrap()
            .contains("--apply")
    );
    assert!(!home.join(".claude").exists());
    assert!(!home.join(".agents").exists());
    assert!(!home.join(".gemini").exists());
    assert_eq!(
        fs::metadata(&home).unwrap().permissions().mode(),
        before_mode
    );
}

#[test]
fn detects_current_stale_contract_and_locally_modified_copies_across_all_three_hosts() {
    let dir = TempDir::new();
    let home = dir.path().join("home");
    let source = dir.path().join("source");
    fs::create_dir_all(home.join(".gemini/config/skills")).unwrap();
    let profile = home.join(format!(
        ".t3/userdata/providers/antigravity/{}/config",
        "a".repeat(64)
    ));
    fs::create_dir_all(&profile).unwrap();
    symlink(home.join(".gemini/config/skills"), profile.join("skills")).unwrap();
    write_skill(&source, "# Checklist", None);

    write_skill(
        &home.join(".claude/skills/checklist"),
        "# Checklist",
        Some(("0.1.0", "2026-07-28")),
    );
    write_skill(
        &home.join(".agents/skills/checklist"),
        "# Checklist",
        Some(("0.0.9", "2025-11-25")),
    );
    write_skill(
        &home.join(".gemini/config/skills/checklist"),
        "# Checklist",
        Some(("0.1.0", "2026-07-28")),
    );
    fs::write(
        home.join(".gemini/config/skills/checklist/references/work.md"),
        "# User edit\n",
    )
    .unwrap();

    let report = inspect(Some(&home), Some(&source), "0.1.0", "2026-07-28");
    assert_eq!(report["hosts"]["claude"]["status"], "current");
    assert_eq!(report["hosts"]["claude"]["contract_match"], true);
    assert!(report["hosts"]["claude"]["recovery_instruction"].is_null());
    assert_eq!(report["hosts"]["codex"]["status"], "stale");
    assert_eq!(report["hosts"]["codex"]["contract_match"], false);
    assert_eq!(report["hosts"]["gemini"]["route_available"], true);
    assert_eq!(report["hosts"]["gemini"]["status"], "locally_modified");
    assert_eq!(
        report["hosts"]["gemini"]["t3_profiles"]["linked_to_global"],
        1
    );
    let recovery = report["recovery_instruction"].as_str().unwrap();
    assert!(recovery.contains("codex"));
    assert!(recovery.contains("local edits"));
}

#[test]
fn container_host_context_reports_honest_unavailability_and_attaches_to_service_info() {
    let report = inspect(None, None, "0.1.0", "2026-07-28");
    assert_eq!(report["inspection"], "unavailable_from_host_context");
    assert_eq!(report["server_contract"]["server_version"], "0.1.0");
    assert!(
        report["recovery_instruction"]
            .as_str()
            .unwrap()
            .contains("install_skill.py --status")
    );

    let disc = disconnected(
        &json!(1),
        "tools/call",
        &json!({"name": "service_info"}),
        false,
        "disconnected",
    );
    assert_eq!(disc["result"]["structuredContent"]["connected"], false);
    assert_eq!(
        disc["result"]["structuredContent"]["worker_skill"]["inspection"],
        "unavailable_from_host_context"
    );

    let body = json!({"version": "0.1.0", "capabilities": ["mcp"]});
    let mut reply = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "result": {
            "isError": false,
            "content": [{"type": "text", "text": body.to_string()}],
            "structuredContent": body
        }
    });
    attach_to_service_info(&mut reply, false);
    assert_eq!(
        reply["result"]["structuredContent"]["worker_skill"]["server_contract"]["server_version"],
        "0.1.0"
    );
    let text_json: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        text_json["worker_skill"]["inspection"],
        "unavailable_from_host_context"
    );
}

#[test]
fn real_repo_skill_digest_matches_deterministic_tree_hash() {
    let repo_skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../skills/checklist");
    let files = tree_files(&repo_skill).unwrap();
    assert!(files.contains_key("SKILL.md"));
    assert!(files.contains_key("references/setup.md"));
    let digest = tree_hash(&files);
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    );
}

#[test]
fn inspects_symlink_unmanaged_alternate_codex_and_missing_linked_reference() {
    let dir = TempDir::new();
    let home = dir.path().join("home");
    let source = dir.path().join("source");
    fs::create_dir_all(home.join(".claude/skills")).unwrap();
    fs::create_dir_all(home.join(".gemini/config/skills")).unwrap();
    write_skill(&source, "# Checklist", None);
    symlink(&source, home.join(".claude/skills/checklist")).unwrap();
    write_skill(&home.join(".codex/skills/checklist"), "# Alternate", None);
    write_skill(&home.join(".agents/skills/checklist"), "# Unmanaged", None);

    let gemini_dir = home.join(".gemini/config/skills/checklist");
    write_skill(&gemini_dir, "# Checklist", Some(("0.1.0", "2026-07-28")));
    let mut receipt: Value = serde_json::from_str(
        &fs::read_to_string(gemini_dir.join(".checklist-skill-receipt.json")).unwrap(),
    )
    .unwrap();
    receipt["linked_references"] = json!(["references/work.md", "references/missing.md"]);
    fs::write(
        gemini_dir.join(".checklist-skill-receipt.json"),
        receipt.to_string(),
    )
    .unwrap();

    let report = inspect(Some(&home), Some(&source), "0.1.0", "2026-07-28");
    assert_eq!(report["hosts"]["claude"]["status"], "symlinked");
    assert_eq!(report["hosts"]["claude"]["contract_match"], true);
    assert_eq!(report["hosts"]["codex"]["status"], "unmanaged");
    assert_eq!(
        report["hosts"]["codex"]["alternate_discovery"]["skill_name"],
        "checklist"
    );
    assert_eq!(report["hosts"]["gemini"]["status"], "stale");
    assert_eq!(report["hosts"]["gemini"]["discoverable"], false);
}
