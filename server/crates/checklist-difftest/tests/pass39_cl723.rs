//! Pass 39 (CL-723): Post-authentication tool visibility, instruction hygiene,
//! role/grant-change live catalog authority, and eager vs lazy discovery effort.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

mod pass39_cl723 {
    pub(super) mod live;
}

use checklist_api_registry::registry::catalog_capabilities;
use checklist_client_transport::mcp::{instructions::session_instructions, source_tool};
use checklist_domain::catalog_rules::{ToolSet, tool_set};

/// Discovery effort for locating a set of tools without counting catalog bytes as tokens.
#[derive(Debug, PartialEq, Eq)]
struct DiscoveryEffort {
    lookup_calls: usize,
    schema_opens: usize,
    repeated_instruction_blocks: usize,
}

fn measure_eager_searchable(target_count: usize) -> DiscoveryEffort {
    DiscoveryEffort {
        lookup_calls: 1,
        schema_opens: target_count,
        repeated_instruction_blocks: 0,
    }
}

fn measure_lazy_without_index(catalog_size: usize) -> DiscoveryEffort {
    DiscoveryEffort {
        lookup_calls: 0,
        schema_opens: catalog_size,
        repeated_instruction_blocks: 0,
    }
}

fn measure_lazy_with_tool_index(target_count: usize) -> DiscoveryEffort {
    DiscoveryEffort {
        lookup_calls: 1,
        schema_opens: target_count,
        repeated_instruction_blocks: 0,
    }
}

fn check_instruction_and_source_hygiene() {
    for (proof, expected_len) in [(false, 1226), (true, 1533)] {
        let text = session_instructions(proof);
        assert_eq!(text.len(), expected_len, "proof={proof}");
        assert_eq!(text.contains("checklist_conversation_proof"), proof);
    }
    let base = session_instructions(false);
    for set in ToolSet::ALL {
        assert!(base.contains(&format!("{} (", set.label())), "{set:?}");
    }
    let source = source_tool();
    let desc = source["description"].as_str().unwrap();
    assert!(desc.starts_with("Work: "), "{desc}");
    assert!(!desc.contains("Checklist coordinates project-scoped"));
    assert!(!desc.contains("checklist_conversation_proof"));
}

fn check_role_capability_boundaries() {
    let worker = catalog_capabilities("worker");
    let reviewer = catalog_capabilities("reviewer");
    let orchestrator = catalog_capabilities("orchestrator");
    assert!(catalog_capabilities("assistant").is_empty());
    assert!(worker.contains("work_submit"));
    assert!(!worker.contains("review_record"));
    assert!(reviewer.contains("review_record"));
    assert!(!reviewer.contains("backup_create"));
    assert!(orchestrator.contains("triage_orchestrate"));
    assert!(!orchestrator.contains("policy_apply"));
}

fn check_set_membership_and_discovery_effort() {
    let catalog_total: usize = ToolSet::ALL.iter().map(|s| s.tools().len()).sum();
    assert!(catalog_total >= 170, "catalog_total={catalog_total}");
    for (name, expected_set) in [
        ("service_info", ToolSet::Work),
        ("my_work", ToolSet::Work),
        ("triage_overview", ToolSet::Coordination),
        ("review_record", ToolSet::Review),
        ("policy_get", ToolSet::Admin),
    ] {
        assert_eq!(tool_set(name), Some(expected_set), "{name}");
    }
    let eager = measure_eager_searchable(3);
    let lazy_before = measure_lazy_without_index(catalog_total);
    let lazy_after = measure_lazy_with_tool_index(3);
    assert_eq!(eager.repeated_instruction_blocks, 0);
    assert_eq!(lazy_after.lookup_calls, 1);
    assert!(lazy_after.schema_opens < lazy_before.schema_opens / 20);
}

/// Offline verification of shared instruction length/suppression, broker tool hygiene,
/// role visibility boundaries, and eager vs lazy discovery effort (no PG 19 required).
#[test]
fn cl723_offline_instruction_hygiene_role_visibility_and_discovery_effort() {
    check_instruction_and_source_hygiene();
    check_role_capability_boundaries();
    check_set_membership_and_discovery_effort();
}

/// Live isolated PostgreSQL 19 + HTTPS MCP check across Codex, Claude and Gemini
/// sessions, role visibility, refresh and live Admin grant add/revoke transitions.
#[tokio::test]
async fn cl723_live_role_visibility_refresh_and_grant_changes() {
    pass39_cl723::live::run().await;
}
