//! Drift without `CHECKLIST_SKILL_SOURCE`, absolute recovery commands and host routes (CL-330).

use super::super::inspect;
use super::{CONTRACT, RECEIPT_NOW, Receipt, TempDir, fixture_home, write_skill};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// A Checklist source checkout with an installer and its skill.
fn checkout(dir: &TempDir, name: &str, body: &str) -> PathBuf {
    let root = dir.path().join(name);
    fs::create_dir_all(root.join("script")).unwrap();
    fs::write(
        root.join("script/install_skill.py"),
        "# installer fixture\n",
    )
    .unwrap();
    write_skill(&root.join("skills/checklist"), body, None);
    root
}

/// Inspect with `CHECKLIST_SKILL_SOURCE` unset.
fn unconfigured(home: &Path, checkouts: &[&Path]) -> Value {
    inspect(home, None, checkouts, CONTRACT)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[test]
fn unset_source_compares_with_the_receipt_installer_checkout() {
    let dir = TempDir::new();
    let home = fixture_home(&dir);
    let root = checkout(&dir, "checkout with space", "# Newer");
    let installer = root.join("script/install_skill.py");
    let receipt = Receipt {
        contract: CONTRACT,
        installer: Some(&installer),
    };
    let claude = home.join(".claude/skills/checklist");
    write_skill(&claude, "# Older", Some(&receipt));

    let report = unconfigured(&home, &[]);
    assert_eq!(report["hosts"]["claude"]["status"], "stale");
    assert_eq!(report["hosts"]["claude"]["contract_match"], false);
    assert_eq!(report["all_available_current"], false);
    assert_eq!(report["installer"], installer.to_string_lossy().as_ref());
    let command = format!(
        "`python3 '{}' --apply --source '{}'`",
        installer.display(),
        root.join("skills/checklist").display()
    );
    let recovery = text(&report["recovery_instruction"]);
    assert!(recovery.contains(&command), "{recovery}");
    assert!(recovery.contains("for claude, codex, run `"), "{recovery}");

    write_skill(&claude, "# Newer", Some(&receipt));
    let report = unconfigured(&home, &[]);
    assert_eq!(report["hosts"]["claude"]["status"], "current");
    assert_eq!(
        report["hosts"]["claude"]["installed_skill_version"],
        report["expected_version"]
    );
}

#[test]
fn without_any_known_source_a_receipted_copy_is_unverified_not_current() {
    let dir = TempDir::new();
    let home = fixture_home(&dir);
    write_skill(
        &home.join(".claude/skills/checklist"),
        "# Checklist",
        Some(&RECEIPT_NOW),
    );
    let report = unconfigured(&home, &[]);
    let claude = &report["hosts"]["claude"];
    assert_eq!(claude["status"], "unverified");
    assert_eq!(claude["contract_match"], false);
    assert!(report["expected_digest"].is_null());
    assert!(report["installer"].is_null());
    assert!(text(&report["recovery_instruction"]).contains("no installer was found"));
    assert_eq!(report["all_available_current"], false);
}

#[test]
fn a_known_checkout_supplies_the_expected_skill_and_installer() {
    let dir = TempDir::new();
    let home = fixture_home(&dir);
    let root = checkout(&dir, "checkout", "# Checklist");
    for target in [".claude/skills/checklist", ".agents/skills/checklist"] {
        write_skill(&home.join(target), "# Checklist", Some(&RECEIPT_NOW));
    }
    let report = unconfigured(&home, &[&root]);
    assert_eq!(report["all_available_current"], true);
    assert!(report["recovery_instruction"].is_null());
    let expected = fs::canonicalize(root.join("skills/checklist")).unwrap();
    assert_eq!(
        report["expected_source"],
        expected.to_string_lossy().as_ref()
    );

    write_skill(&root.join("skills/checklist"), "# Changed", None);
    let report = unconfigured(&home, &[&root]);
    assert_eq!(report["hosts"]["claude"]["status"], "stale");
    let recovery = text(&report["recovery_instruction"]);
    let installer = root.join("script/install_skill.py");
    assert!(recovery.contains(&format!("`python3 {} --apply", installer.display())));
}

#[test]
fn hosts_without_their_folder_are_unavailable_and_codex_uses_its_existing_route() {
    let dir = TempDir::new();
    let bare = dir.path().join("bare");
    fs::create_dir_all(&bare).unwrap();
    let report = unconfigured(&bare, &[]);
    for host in ["claude", "codex", "gemini"] {
        assert_eq!(report["hosts"][host]["route_available"], false);
        assert_eq!(report["hosts"][host]["status"], "unavailable");
    }
    let recovery = text(&report["recovery_instruction"]);
    assert!(
        recovery.starts_with("No supported skill discovery route"),
        "{recovery}"
    );
    assert_eq!(
        fs::read_dir(&bare).unwrap().count(),
        0,
        "nothing was created"
    );

    fs::create_dir_all(bare.join(".codex")).unwrap();
    let report = unconfigured(&bare, &[]);
    let codex = &report["hosts"]["codex"];
    assert_eq!(codex["discovery_route"], "codex_home_skills");
    assert_eq!(
        codex["path"],
        bare.join(".codex/skills/checklist")
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(codex["status"], "missing");
}

#[test]
fn one_recovery_names_every_blocked_copy_with_one_absolute_command() {
    let dir = TempDir::new();
    let home = fixture_home(&dir);
    let root = checkout(&dir, "checkout", "# Checklist");
    for target in [".claude/skills/checklist", ".agents/skills/checklist"] {
        let path = home.join(target);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("SKILL.md"), "---\nname: other\n---\n").unwrap();
    }
    let report = unconfigured(&home, &[&root]);
    let recovery = text(&report["recovery_instruction"]);
    assert!(recovery.contains(".claude/skills/checklist"), "{recovery}");
    assert!(recovery.contains(".agents/skills/checklist"), "{recovery}");
    assert_eq!(recovery.matches('`').count(), 2, "one command: {recovery}");
    let installer = root.join("script/install_skill.py");
    assert!(recovery.contains(&format!("`python3 {} --apply", installer.display())));
}
