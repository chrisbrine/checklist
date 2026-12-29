use super::tree::{tree_files, tree_hash};
use super::{Contract, attach_to_service_info, disconnected, host_context_report, inspect};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod drift;

const CONTRACT: Contract<'static> = Contract {
    server_version: "0.1.0",
    mcp_protocol: "2026-07-28",
};
/// `scripts/test_install_skill_package.py` asserts the same digest for the same tree.
const PYTHON_VECTOR_DIGEST: &str =
    "274c6e7df3842fc53f565bbe5e565dca5a687f20191b0c34059ae8fe9e5d8896";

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

/// What a fixture receipt records.
struct Receipt<'a> {
    contract: Contract<'a>,
    installer: Option<&'a Path>,
}

const RECEIPT_NOW: Receipt<'static> = Receipt {
    contract: CONTRACT,
    installer: None,
};

fn write_skill(root: &Path, body: &str, receipt: Option<&Receipt<'_>>) {
    fs::create_dir_all(root.join("references")).unwrap();
    let skill = format!(
        "---\nname: checklist\ndescription: fixture\n---\n{body}\n[Work](references/work.md)\n"
    );
    fs::write(root.join("SKILL.md"), skill).unwrap();
    fs::write(root.join("references/work.md"), "# Work\n").unwrap();
    if let Some(receipt) = receipt {
        write_receipt(root, receipt);
    }
}

fn write_receipt(root: &Path, receipt: &Receipt<'_>) {
    let files = tree_files(root).unwrap();
    let digest = tree_hash(&files);
    let body = json!({
        "skill": "checklist",
        "installer": receipt.installer,
        "skill_version": receipt.contract.version_label(&digest),
        "skill_digest": digest,
        "tree_sha256": digest,
        "server_contract": receipt.contract.to_json(),
        "linked_references": ["references/work.md"],
        "files": files,
    });
    fs::write(root.join(".checklist-skill-receipt.json"), body.to_string()).unwrap();
}

/// A home with the Claude and Codex (`~/.agents`) folders.
fn fixture_home(dir: &TempDir) -> PathBuf {
    let home = dir.path().join("home");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join(".agents")).unwrap();
    home
}

/// Inspect the fixture home with `CHECKLIST_SKILL_SOURCE` set and no known checkout.
fn configured(dir: &TempDir, source: &Path) -> Value {
    inspect(&dir.path().join("home"), Some(source), &[], CONTRACT)
}

#[test]
fn reports_missing_available_and_unavailable_gemini_without_mutating_fs() {
    let dir = TempDir::new();
    let home = fixture_home(&dir);
    let source = dir.path().join("source");
    write_skill(&source, "# Checklist", None);
    #[cfg(unix)]
    let before_mode = {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(&home).unwrap().permissions().mode()
    };

    let report = configured(&dir, &source);
    assert_eq!(report["all_available_current"], false);
    assert_eq!(report["server_contract"], CONTRACT.to_json());
    assert_eq!(report["hosts"]["claude"]["status"], "missing");
    assert_eq!(report["hosts"]["claude"]["route_available"], true);
    assert_eq!(report["hosts"]["codex"]["status"], "missing");
    assert_eq!(
        report["hosts"]["codex"]["discovery_route"],
        "codex_user_agent_skills"
    );
    assert_eq!(report["hosts"]["gemini"]["status"], "unavailable");
    assert_eq!(report["hosts"]["gemini"]["route_available"], false);
    let recovery = report["recovery_instruction"].as_str().unwrap();
    assert!(recovery.contains("no installer was found"), "{recovery}");
    assert!(recovery.contains("for claude, codex, run `"), "{recovery}");
    assert!(!home.join(".claude/skills").exists());
    assert!(!home.join(".agents/skills").exists());
    assert!(!home.join(".gemini").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&home).unwrap().permissions().mode(),
            before_mode
        );
    }
}

#[test]
fn detects_current_stale_contract_and_locally_modified_copies_across_all_three_hosts() {
    let dir = TempDir::new();
    let home = fixture_home(&dir);
    let source = dir.path().join("source");
    fs::create_dir_all(home.join(".gemini/config/skills")).unwrap();
    write_skill(&source, "# Checklist", None);
    let old_contract = Receipt {
        contract: Contract {
            server_version: "0.0.9",
            mcp_protocol: "2025-11-25",
        },
        installer: None,
    };
    let gemini = home
        .join(".gemini")
        .join("config")
        .join("skills")
        .join("checklist");
    write_skill(
        &home.join(".claude").join("skills").join("checklist"),
        "# Checklist",
        Some(&RECEIPT_NOW),
    );
    write_skill(
        &home.join(".agents").join("skills").join("checklist"),
        "# Checklist",
        Some(&old_contract),
    );
    write_skill(&gemini, "# Checklist", Some(&RECEIPT_NOW));
    fs::write(gemini.join("references/work.md"), "# User edit\n").unwrap();

    let report = configured(&dir, &source);
    assert_eq!(report["hosts"]["claude"]["status"], "current");
    assert_eq!(report["hosts"]["claude"]["contract_match"], true);
    assert_eq!(report["hosts"]["codex"]["status"], "stale");
    assert_eq!(report["hosts"]["codex"]["contract_match"], false);
    assert_eq!(report["hosts"]["gemini"]["route_available"], true);
    assert_eq!(report["hosts"]["gemini"]["status"], "locally_modified");
    assert_eq!(report["hosts"]["gemini"]["availability"], "modified");
    let recovery = report["recovery_instruction"].as_str().unwrap();
    assert!(recovery.contains(" for codex."), "{recovery}");
    let review = format!("Move the local or unmanaged copies in {}", gemini.display());
    assert!(recovery.starts_with(&review), "{recovery}");
    assert!(!recovery.contains("merge"), "{recovery}");
}

#[test]
fn container_host_context_reports_honest_unavailability_and_attaches_to_service_info() {
    let report = host_context_report(CONTRACT);
    assert_eq!(report["inspection"], "unavailable_from_host_context");
    assert_eq!(report["server_contract"]["server_version"], "0.1.0");
    let recovery = report["recovery_instruction"].as_str().unwrap();
    assert!(
        recovery.contains(
            "`python3 /workspaces/checklist/script/install_skill.py --status \
--server-version 0.1.0 --mcp-protocol 2026-07-28`"
        ),
        "{recovery}"
    );

    let disc = disconnected(
        &json!(1),
        "tools/call",
        &json!({"name": "service_info"}),
        false,
        "no verified channel",
    );
    assert_eq!(disc["result"]["structuredContent"]["connected"], false);
    assert_eq!(
        disc["result"]["structuredContent"]["message"],
        "no verified channel"
    );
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
fn digest_matches_the_python_vector() {
    let dir = TempDir::new();
    let vector = dir.path().join("vector");
    fs::create_dir_all(vector.join("references")).unwrap();
    fs::write(
        vector.join("SKILL.md"),
        "---\nname: checklist\ndescription: vector\n---\n# Vector\n[Work](references/work.md)\n",
    )
    .unwrap();
    fs::write(vector.join("references/work.md"), "# Work\n").unwrap();
    fs::write(vector.join(".checklist-skill-receipt.json"), "{}").unwrap();
    let files = tree_files(&vector).unwrap();
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        ["SKILL.md", "references/work.md"]
    );
    assert_eq!(tree_hash(&files), PYTHON_VECTOR_DIGEST);
}

#[test]
fn real_repo_skill_digest_is_deterministic() {
    let repo_skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../skills/checklist");
    let files = tree_files(&repo_skill).unwrap();
    assert!(files.contains_key("SKILL.md"));
    assert!(files.contains_key("references/setup.md"));
    let digest = tree_hash(&files);
    assert_eq!(digest, tree_hash(&tree_files(&repo_skill).unwrap()));
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    );
}

fn create_dir_link(source: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(source, link).unwrap();
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(source)
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn inspects_symlink_unmanaged_codex_and_unreadable_receipt() {
    let dir = TempDir::new();
    let home = fixture_home(&dir);
    let source = dir.path().join("source");
    fs::create_dir_all(home.join(".claude").join("skills")).unwrap();
    fs::create_dir_all(home.join(".gemini").join("config").join("skills")).unwrap();
    write_skill(&source, "# Checklist", None);
    let claude_link = home.join(".claude").join("skills").join("checklist");
    create_dir_link(&source, &claude_link);
    write_skill(&home.join(".codex").join("skills").join("checklist"), "# Second copy", None);
    write_skill(&home.join(".agents").join("skills").join("checklist"), "# Unmanaged", None);
    let gemini = home
        .join(".gemini")
        .join("config")
        .join("skills")
        .join("checklist");
    write_skill(&gemini, "# Checklist", Some(&RECEIPT_NOW));
    fs::write(gemini.join(".checklist-skill-receipt.json"), "{broken").unwrap();

    let report = configured(&dir, &source);
    assert_eq!(report["hosts"]["claude"]["status"], "symlinked");
    assert_eq!(report["hosts"]["claude"]["contract_match"], true);
    let codex = &report["hosts"]["codex"];
    assert_eq!(codex["status"], "unmanaged");
    assert_eq!(codex["discovery_route"], "codex_user_agent_skills");
    let gemini = &report["hosts"]["gemini"];
    assert_eq!(gemini["status"], "unreadable_receipt");
    assert_eq!(gemini["availability"], "unavailable");
    assert_eq!(
        gemini["discoverable"], true,
        "SKILL.md still names checklist"
    );
    let recovery = report["recovery_instruction"].as_str().unwrap();
    assert!(recovery.contains(&gemini_path(&home)), "{recovery}");
    assert!(recovery.ends_with(" for codex."), "{recovery}");
}

fn gemini_path(home: &Path) -> String {
    home.join(".gemini")
        .join("config")
        .join("skills")
        .join("checklist")
        .to_string_lossy()
        .into_owned()
}
