//! Negative-fixture and standalone packaged-skill checks for CL-662.
//! These checks run both offline (without PostgreSQL 19) and against the live catalog.

use super::{
    catalog::{CatalogSnapshot, Finding, FindingKind, retire_to_trash},
    prompt_audit::{PromptSurface, audit_prompt_surface, audit_repo_app_prompts},
    skill_audit::{InstalledSkillHome, audit_skill_package},
};
use std::{fs, path::Path};

/// Run all negative-fixture detections against `catalog` (works offline and with live PG 19).
pub(crate) fn run_negative_fixtures(catalog: &CatalogSnapshot) {
    assert_stale_app_prompt_detected(catalog);
    assert_missing_skill_resource_detected(catalog);
    assert_stale_skill_json_and_hidden_capability_detected(catalog);
}

/// Run the standalone packaged-skill + app-prompt audit using the offline fixture catalog.
pub(crate) fn run_standalone_clean_audit() {
    let catalog = CatalogSnapshot::offline_fixture();
    let installed = InstalledSkillHome::install_from_repo();
    for root in [&installed.claude, &installed.codex, &installed.gemini] {
        let findings = audit_skill_package(root, &catalog);
        assert!(
            findings.is_empty(),
            "unexpected skill drift findings: {findings:#?}"
        );
    }
    let prompt_findings = audit_repo_app_prompts(&catalog);
    assert!(
        prompt_findings.is_empty(),
        "unexpected app prompt drift findings: {prompt_findings:#?}"
    );
    run_negative_fixtures(&catalog);
}

fn assert_stale_app_prompt_detected(catalog: &CatalogSnapshot) {
    let unsupported = PromptSurface {
        file: "fixture/StaleHandoffPrompt.swift".into(),
        command: "work_claim_legacy".into(),
        text: "Call `work_claim_legacy` and omit `command_id` (check `command_status`).".into(),
        declared_args: vec!["project_id".into(), "task_id".into()],
        requires_mcp_retry_rule: true,
    };
    let mut f1 = Vec::new();
    audit_prompt_surface(&unsupported, catalog, &mut f1);
    assert_has_finding(
        &f1,
        FindingKind::UnsupportedMethod,
        "fixture/StaleHandoffPrompt.swift",
        "work_claim_legacy",
    );

    let stale_arg = PromptSurface {
        file: "fixture/StaleSetupPrompt.swift".into(),
        command: "project_resolve".into(),
        text: "Call `project_resolve` with `workspace_path` and generate a fresh UUID command_id."
            .into(),
        declared_args: vec!["workspace_path".into()],
        requires_mcp_retry_rule: true,
    };
    let mut f2 = Vec::new();
    audit_prompt_surface(&stale_arg, catalog, &mut f2);
    assert_has_finding(
        &f2,
        FindingKind::StaleArgument,
        "fixture/StaleSetupPrompt.swift",
        "project_resolve",
    );
    assert_has_finding(
        &f2,
        FindingKind::MismatchedRetryRule,
        "fixture/StaleSetupPrompt.swift",
        "command_id",
    );
}

fn assert_missing_skill_resource_detected(catalog: &CatalogSnapshot) {
    let installed = InstalledSkillHome::install_from_repo();
    let broken =
        std::env::temp_dir().join(format!("cl662-missing-{}", uuid::Uuid::new_v4().simple()));
    copy_dir_all(&installed.claude, &broken);
    let removed = broken.join("references/quick-start.md");
    retire_to_trash(&removed, "fixture-missing-ref");
    assert!(
        !removed.exists(),
        "fixture reference should be moved out to Trash"
    );

    let findings = audit_skill_package(&broken, catalog);
    retire_to_trash(&broken, "fixture-broken-skill");

    assert_has_finding(
        &findings,
        FindingKind::MissingLink,
        "SKILL.md",
        "references/quick-start.md",
    );
    assert_has_finding(
        &findings,
        FindingKind::MissingLink,
        ".checklist-skill-receipt.json",
        "references/quick-start.md",
    );
}

fn assert_stale_skill_json_and_hidden_capability_detected(catalog: &CatalogSnapshot) {
    let installed = InstalledSkillHome::install_from_repo();
    let mutated =
        std::env::temp_dir().join(format!("cl662-mutated-{}", uuid::Uuid::new_v4().simple()));
    copy_dir_all(&installed.codex, &mutated);

    // 1. Inject stale/hidden argument `command_id` on read tool `task_context`, renamed `ticket_id`
    //    on `work_claim`, and stale nested `acceptance_evidence[].evidence_refs[].artifact_id` on `work_submit`.
    let worker_guide = mutated.join("references/worker-guide.md");
    let mut wg = fs::read_to_string(&worker_guide).expect("read worker-guide");
    wg.push_str("\n\nExtra stale `task_context` example:\n\n```json\n{\"project_id\":\"<p>\",\"task_id\":\"EX-1\",\"command_id\":\"00000000-0000-4000-8000-000000000001\"}\n```\n");
    wg.push_str("\nExtra stale `work_claim` example:\n\n```json\n{\"project_id\":\"<p>\",\"ticket_id\":\"EX-1\",\"expected_revision\":1}\n```\n");
    wg.push_str("\nExtra stale nested `work_submit` example:\n\n```json\n{\"project_id\":\"<p>\",\"attempt_id\":\"<a>\",\"claim_token\":\"<t>\",\"expected_revision\":1,\"acceptance_evidence\":[{\"item\":0,\"evidence_refs\":[{\"kind\":\"attachment\",\"artifact_id\":\"<bad>\",\"sha256\":\"<sha>\"}]}]}\n```\n");
    fs::write(&worker_guide, wg).expect("write mutated worker-guide");

    // 2. Inject ungranted capability `backup_create` into `reviewer-guide.md` + fresh UUID retry rule violation.
    let reviewer_guide = mutated.join("references/reviewer-guide.md");
    let mut rg = fs::read_to_string(&reviewer_guide).expect("read reviewer-guide");
    rg.push_str("\n\nHidden admin `backup_create` example (generate a fresh UUID command_id):\n\n```json\n{\"project_id\":\"<p>\"}\n```\n");
    fs::write(&reviewer_guide, rg).expect("write mutated reviewer-guide");

    let findings = audit_skill_package(&mutated, catalog);
    retire_to_trash(&mutated, "fixture-mutated-skill");

    assert_has_finding(
        &findings,
        FindingKind::StaleArgument,
        "references/worker-guide.md",
        "task_context",
    );
    assert_has_finding(
        &findings,
        FindingKind::StaleArgument,
        "references/worker-guide.md",
        "work_claim",
    );
    assert!(
        findings.iter().any(|f| {
            f.kind == FindingKind::StaleArgument
                && f.file == "references/worker-guide.md"
                && f.command == "work_submit"
                && f.detail
                    .contains("`acceptance_evidence[].evidence_refs[].artifact_id`")
        }),
        "expected nested StaleArgument for acceptance_evidence[].evidence_refs[].artifact_id in:\n{findings:#?}"
    );
    assert_has_finding(
        &findings,
        FindingKind::HiddenCapability,
        "references/reviewer-guide.md",
        "backup_create",
    );
    assert_has_finding(
        &findings,
        FindingKind::MismatchedRetryRule,
        "references/reviewer-guide.md",
        "command_id",
    );
}

fn assert_has_finding(findings: &[Finding], kind: FindingKind, file: &str, command: &str) {
    assert!(
        findings
            .iter()
            .any(|f| f.kind == kind && f.file == file && f.command == command),
        "expected finding ({kind:?}, file={file}, command={command}) not found in:\n{findings:#?}"
    );
}

fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir copy dst");
    for entry in fs::read_dir(src).expect("readdir copy src").flatten() {
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_all(&from, &to);
        } else {
            fs::copy(&from, &to).expect("copy fixture file");
        }
    }
}
