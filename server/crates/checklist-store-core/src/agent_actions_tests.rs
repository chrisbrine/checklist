use super::*;
use serde_json::json;

const METHODS: [&str; 9] = [
    "task_context",
    "batch_get",
    "batch_list",
    "review_request_get",
    "review_context",
    "review_prepare",
    "review_prepare_assessment",
    "review_batch_inputs",
    "work_validate",
];

#[test]
fn each_workflow_read_keeps_its_exact_capability_and_explicit_roles() {
    for method in METHODS {
        let actions = workflow_actions(method);
        assert_eq!(actions.len(), 2, "{method}");
        for (action, role) in actions.iter().zip(["worker", "reviewer"]) {
            assert_eq!(action.method, method);
            assert_eq!(action.capability, method);
            assert_eq!(action.role, role);
            assert!(matches!(action.permission, Permission::Read));
        }
    }
    assert_eq!(workflow_actions("work_submit_prepare").len(), 1);
    assert_eq!(workflow_actions("work_submit_prepare")[0].role, "worker");
    assert_eq!(workflow_actions("unregistered")[0].role, "worker");
}

fn live(role: &str, method: &str) -> LiveAgentActions {
    LiveAgentActions {
        project: "synthetic-project".into(),
        generation: 1,
        permission: "read".into(),
        roles: json!([role]),
        capabilities: std::array::from_fn(|_| json!([method])),
        owner_capabilities: None,
    }
}

fn assert_grant_layers(role: &str, method: &'static str) {
    assert!(
        workflow_action(&live(role, method), method).is_some(),
        "{role}/{method}"
    );
    for denied in 0..4 {
        let mut fixture = live(role, method);
        fixture.capabilities[denied] = json!([]);
        assert!(
            workflow_action(&fixture, method).is_none(),
            "{role}/{method}/{denied}"
        );
    }
}

#[test]
fn every_workflow_read_requires_each_capability_intersection_and_explicit_role() {
    for method in METHODS {
        for role in ["worker", "reviewer"] {
            assert_grant_layers(role, method);
        }
        for role in ["assistant", "orchestrator"] {
            assert!(
                workflow_action(&live(role, method), method).is_none(),
                "{role}/{method}"
            );
        }
    }
}

#[test]
fn owner_override_extends_worker_calls_without_adding_roles_or_native_report_authority() {
    let action = read_action("project_list");
    let mut grants = live("worker", "project_list");
    grants.capabilities[0] = json!([]);
    grants.owner_capabilities = Some(json!(["full"]));
    assert!(grants.permits(action));

    let report = CODEX_HANDOFF_REPORT_CAPABILITY;
    grants.capabilities[1..].fill(json!([report]));
    assert!(!grants.permits(read_action(report)));

    grants.roles = json!(["reviewer"]);
    grants.capabilities[1..].fill(json!(["project_list"]));
    assert!(!grants.permits(action));
    assert!(!grants.permits(AgentAction {
        role: "reviewer",
        ..action
    }));
}

fn write_action(method: &'static str, role: &'static str) -> AgentAction {
    AgentAction {
        role,
        permission: Permission::Write,
        ..read_action(method)
    }
}

fn full_worker(permission: &str) -> LiveAgentActions {
    LiveAgentActions {
        permission: permission.into(),
        capabilities: std::array::from_fn(|_| json!([FULL_AGENT_CAPABILITY])),
        ..live("worker", "unused")
    }
}

const FULL_ROLE_ACTIONS: [(&str, &str); 5] = [
    ("review_record", "reviewer"),
    ("batch_review_record", "reviewer"),
    ("review_draft_save", "reviewer"),
    ("review_evidence_add", "reviewer"),
    ("triage_orchestrate", "orchestrator"),
];

#[test]
fn full_worker_session_holds_reviewer_and_orchestrator_actions() {
    let grants = full_worker("write");
    for (method, role) in FULL_ROLE_ACTIONS {
        assert!(grants.permits(write_action(method, role)), "{method}");
    }
    assert!(grants.permits(write_action("work_claim", "worker")));
    assert!(!grants.permits(write_action(FULL_AGENT_CAPABILITY, "reviewer")));
    assert!(!grants.permits(write_action("review_record", "assistant")));
}

#[test]
fn full_roles_keep_workspace_permission_and_machine_ceiling() {
    let read_only = full_worker("read");
    for (method, role) in FULL_ROLE_ACTIONS {
        assert!(!read_only.permits(write_action(method, role)), "{method}");
    }
    assert!(read_only.permits(AgentAction {
        role: "reviewer",
        ..read_action("review_context")
    }));
    let mut ceiling = full_worker("write");
    ceiling.capabilities[3] = json!(["work_claim"]);
    assert!(!ceiling.permits(write_action("review_record", "reviewer")));
    ceiling.capabilities[3] = json!(["review_record"]);
    assert!(ceiling.permits(write_action("review_record", "reviewer")));
}

#[test]
fn explicit_grants_keep_their_exact_roles() {
    let action = write_action("review_record", "reviewer");
    let mut worker = live("worker", "review_record");
    worker.permission = "write".into();
    assert!(!worker.permits(action));
    for layer in 0..3 {
        let mut partial = full_worker("write");
        partial.capabilities[layer] = json!(["review_record"]);
        assert!(!partial.permits(action), "{layer}");
    }
    let mut reviewer = live("reviewer", "review_record");
    reviewer.permission = "write".into();
    assert!(reviewer.permits(action));
    assert!(!reviewer.permits(write_action("review_record", "orchestrator")));
    let mut no_worker = full_worker("write");
    no_worker.roles = json!(["reviewer"]);
    assert!(!no_worker.permits(write_action("triage_orchestrate", "orchestrator")));
}

#[test]
fn full_session_with_an_attested_reviewer_role_records_reviews() {
    let mut grants = full_worker("write");
    grants.roles = json!(["reviewer", "worker"]);
    assert!(grants.permits(write_action("review_record", "reviewer")));
    assert!(grants.permits(write_action("triage_orchestrate", "orchestrator")));
}

#[test]
fn owner_full_replacement_supplies_the_full_roles() {
    let mut grants = full_worker("write");
    grants.capabilities[0] = json!(["work_claim"]);
    let action = write_action("review_record", "reviewer");
    assert!(!grants.permits(action));
    grants.owner_capabilities = Some(json!([FULL_AGENT_CAPABILITY]));
    assert!(grants.permits(action));
}
