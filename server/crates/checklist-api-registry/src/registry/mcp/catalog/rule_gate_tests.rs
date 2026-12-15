//! CL-638: the `Needs agent_rule_changes (else CODE).` markers follow the one gate table,
//! and a new `agent_rule_changes` check in the server source fails until it is reviewed.
use super::*;
use checklist_domain::catalog_rules::{RULE_CHANGE_GATES, rule_change_marker};
use std::{collections::BTreeSet, fs, path::Path};

/// Production files with an agent `agent_rule_changes` gate; `RULE_CHANGE_GATES` names
/// the commands that each one refuses.
const GATE_FILES: [&str; 17] = [
    "checklist-object-operations/src/versions/attachment_changes.rs",
    "checklist-store-authority/src/work/claims/recovery.rs",
    "checklist-store-backup-records/src/lib.rs",
    "checklist-store-communication/src/write.rs",
    "checklist-store-identity-service/src/assembly/compatibility.rs",
    "checklist-store-identity-service/src/assembly/compatibility/policy_apply.rs",
    "checklist-store-identity-service/src/assembly/compatibility_reads.rs",
    "checklist-store-media-authoring/src/lib.rs",
    "checklist-store-media-intake/src/engine.rs",
    "checklist-store-media-service/src/media_decisions/mod.rs",
    "checklist-store-project-access/src/transfer/access.rs",
    "checklist-store-project-service/src/projects/mod.rs",
    "checklist-store-project-transfer/src/workflow.rs",
    "checklist-store-records-service/src/retention_records/reads.rs",
    "checklist-store-retention/src/retention_records/queued.rs",
    "checklist-store-review-mutations/src/review/findings.rs",
    "checklist-store-tickets/src/mutations/bulk/operation.rs",
];

/// Production files that store, show or describe the policy switch without gating an
/// agent command (owner app, policy storage, seeds and catalog text).
const OTHER_FILES: [&str; 18] = [
    "checklist-api-registry/src/registry/commands/receipt/pg_seed.rs",
    "checklist-api-registry/src/registry/mcp/families/work.rs",
    "checklist-api-registry/src/registry/mcp/schema/compatibility.rs",
    "checklist-client-transport/src/mcp/instructions.rs",
    "checklist-domain/src/owner_settings_slice/mod.rs",
    "checklist-store-core/migrations/020000_baseline.sql",
    "checklist-store-owner-service/src/owner_inbox/ticket_context/decision.rs",
    "checklist-store-owner-service/src/owner_inbox/ticket_context/eligibility.rs",
    "checklist-store-owner-service/src/owner_inbox/ticket_context/unclaimed_actions.rs",
    "checklist-store-owner-service/src/owner_settings_slice/mod.rs",
    "checklist-store-project-service/src/projects/records.rs",
    "checklist-store-project-transfer/src/export.rs",
    "checklist-store-projects/src/compatibility_policy.rs",
    "checklist-store-projects/src/compatibility_policy/normalization.rs",
    "checklist-store-projects/src/lib.rs",
    "checklist-store-records/src/importer/project/sql/project.sql",
    "checklist-transfer-edge/src/transfer_edge/qualification/mod.rs",
    "checklist-wire/src/catalog_gates.rs",
];

#[test]
fn every_gated_command_is_published_and_carries_its_marker() {
    for (name, _) in RULE_CHANGE_GATES {
        assert!(
            find_tool(name).is_some(),
            "{name} is gated but not published"
        );
    }
    for tool in tools() {
        let definition = tool.definition();
        let description = definition["description"].as_str().unwrap();
        match rule_change_marker(tool.name) {
            Some(marker) => assert!(
                description.contains(&marker),
                "{}: {description}",
                tool.name
            ),
            None => assert!(
                !description.contains("agent_rule_changes (else"),
                "{} is marked but not gated",
                tool.name
            ),
        }
    }
}

#[test]
fn every_agent_rule_changes_source_file_is_reviewed() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut found = BTreeSet::new();
    collect(&crates, &crates, &mut found);
    let known: BTreeSet<String> = GATE_FILES
        .iter()
        .chain(&OTHER_FILES)
        .map(|f| (*f).to_owned())
        .collect();
    let unreviewed: Vec<_> = found.difference(&known).collect();
    let gone: Vec<_> = known.difference(&found).collect();
    assert!(
        unreviewed.is_empty() && gone.is_empty(),
        "review RULE_CHANGE_GATES and this inventory: new {unreviewed:?}, gone {gone:?}"
    );
}

/// Each production `.rs` or `.sql` file below `src` or `migrations` whose code before any
/// `#[cfg(test)]` names `agent_rule_changes`; test files and build output are skipped.
fn collect(root: &Path, dir: &Path, found: &mut BTreeSet<String>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "target" || name == "tests" || name.contains("test") {
            continue;
        }
        if path.is_dir() {
            collect(root, &path, found);
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let production = relative.contains("/src/") || relative.contains("/migrations/");
        if !production || !(name.ends_with(".rs") || name.ends_with(".sql")) {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap_or_default();
        let body = text.split("#[cfg(test)]").next().unwrap_or_default();
        if body.contains("agent_rule_changes") {
            found.insert(relative);
        }
    }
}
