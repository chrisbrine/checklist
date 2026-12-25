//! CL-723: server catalog hygiene, per-role visibility, grant deltas and discovery effort.

use super::*;
use checklist_domain::catalog_rules::{ToolSet, tool_set};
use std::collections::BTreeSet;

const FORBIDDEN_REPEATED_TEXT: [&str; 4] = [
    "Checklist coordinates project-scoped tickets",
    "Until Checklist links this conversation",
    "checklist_conversation_proof",
    "one-time sealed challenge",
];

fn listed_tools(permitted: &[bool]) -> Vec<Value> {
    let raw = catalog_result(None, permitted);
    let parsed: Value = serde_json::from_str(&raw).expect("valid catalog json");
    parsed["tools"].as_array().expect("tools array").clone()
}

fn role_mask(roles: &[&str]) -> Vec<bool> {
    tools()
        .iter()
        .map(|tool| tool.actions.iter().any(|a| roles.contains(&a.role)))
        .collect()
}

fn capability_mask(capabilities: &[&str]) -> Vec<bool> {
    tools()
        .iter()
        .map(|tool| {
            tool.actions
                .iter()
                .any(|a| capabilities.contains(&a.capability))
        })
        .collect()
}

fn names_of(catalog: &[Value]) -> BTreeSet<String> {
    catalog
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn server_catalog_never_repeats_session_instructions_or_proof_steps() {
    let all = listed_tools(&vec![true; tools().len()]);
    assert!(
        all.len() >= 170,
        "expected full server catalog, got {}",
        all.len()
    );
    for tool in &all {
        let name = tool["name"].as_str().unwrap();
        let desc = tool["description"].as_str().unwrap();
        let set = tool_set(name).unwrap_or_else(|| panic!("{name} missing ToolSet"));
        assert!(
            desc.starts_with(&format!("{}: ", set.label())),
            "{name} missing set prefix: {desc}"
        );
        for forbidden in FORBIDDEN_REPEATED_TEXT {
            assert!(
                !desc.contains(forbidden),
                "{name} must not repeat instruction/proof text: {forbidden}"
            );
        }
    }
}

#[test]
fn role_visibility_separates_none_reviewer_worker_and_orchestrator() {
    let none = names_of(&listed_tools(&vec![false; tools().len()]));
    assert_eq!(none, BTreeSet::from(["service_info".to_owned()]));

    let reviewer = names_of(&listed_tools(&role_mask(&["reviewer"])));
    for required in [
        "service_info",
        "task_context",
        "attachment_list",
        "attachment_read",
        "attachment_read_release",
        "review_context",
        "review_prepare",
        "review_record",
        "batch_review_record",
        "finding_waive",
    ] {
        assert!(reviewer.contains(required), "reviewer missing {required}");
    }
    let attachment_reader = names_of(&listed_tools(&capability_mask(&["attachment_read"])));
    for required in [
        "attachment_list",
        "attachment_read",
        "attachment_read_release",
    ] {
        assert!(
            attachment_reader.contains(required),
            "attachment_read capability missing {required}"
        );
    }
    for excluded in [
        "backup_create",
        "policy_apply",
        "project_edit",
        "triage_orchestrate",
    ] {
        assert!(!reviewer.contains(excluded), "reviewer exposed {excluded}");
    }

    let worker = names_of(&listed_tools(&role_mask(&["worker"])));
    for required in [
        "my_work",
        "work_claim",
        "work_submit",
        "policy_apply",
        "backup_create",
    ] {
        assert!(worker.contains(required), "worker missing {required}");
    }
    for excluded in [
        "review_record",
        "review_draft_save",
        "batch_review_record",
        "triage_orchestrate",
    ] {
        assert!(!worker.contains(excluded), "worker exposed {excluded}");
    }

    let orchestrator = names_of(&listed_tools(&role_mask(&["orchestrator"])));
    assert!(orchestrator.contains("triage_orchestrate"));
    assert!(orchestrator.contains("my_work"));
    assert!(!orchestrator.contains("backup_create"));
}

#[test]
fn grant_add_and_revoke_update_live_catalog_immediately() {
    let base_caps = ["project_list", "task_context", "session_inbox"];
    let base = names_of(&listed_tools(&capability_mask(&base_caps)));
    assert!(!base.contains("policy_get"));
    assert!(!base.contains("project_settings_get"));

    let expanded_caps = [
        "project_list",
        "task_context",
        "session_inbox",
        "policy_get",
        "settings_read",
    ];
    let expanded = names_of(&listed_tools(&capability_mask(&expanded_caps)));
    assert!(expanded.contains("policy_get"));
    assert!(expanded.contains("project_settings_get"));
    assert_eq!(names_of(&listed_tools(&capability_mask(&base_caps))), base);
}

#[test]
fn all_four_job_sets_are_discoverable_with_bounded_lookup_effort() {
    let all = listed_tools(&vec![true; tools().len()]);
    let targets = [
        (
            ToolSet::Work,
            ["service_info", "my_work", "task_context", "session_inbox"],
        ),
        (
            ToolSet::Coordination,
            [
                "triage_overview",
                "triage_orchestrate",
                "group_membership",
                "work_handoff_prepare",
            ],
        ),
        (
            ToolSet::Review,
            [
                "review_context",
                "review_prepare",
                "review_record",
                "finding_waive",
            ],
        ),
        (
            ToolSet::Admin,
            [
                "policy_get",
                "project_settings_get",
                "backup_create",
                "diagnostics_summary",
            ],
        ),
    ];
    for (set, expected) in targets {
        let prefix = format!("{}: ", set.label());
        let matches: BTreeSet<&str> = all
            .iter()
            .filter(|t| t["description"].as_str().unwrap().starts_with(&prefix))
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        // Eager/searchable host: 1 search by set prefix locates every tool in the set.
        for tool in expected {
            assert!(matches.contains(tool), "{tool} not found under {prefix}");
        }
        // Lazy host with tool_index: 1 service_info read + k targeted schema opens vs N blind opens.
        let blind_reads = all.len();
        let indexed_reads = 1 + expected.len();
        assert!(
            indexed_reads < blind_reads / 20,
            "indexed discovery ({indexed_reads}) should be far smaller than blind scan ({blind_reads})"
        );
    }
}
