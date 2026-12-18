use super::*;

fn write_action(method: &'static str, role: &'static str) -> AgentAction {
    AgentAction {
        method,
        capability: method,
        role,
        permission: Permission::Write,
    }
}

#[test]
fn finding_admission_keeps_worker_first_and_exact_reviewer_write_action() {
    for method in ["finding_severity_set", "finding_waive"] {
        let actual: Vec<_> = finding_actions(write_action(method, "worker"))
            .into_iter()
            .map(|a| (a.role, a.method, a.capability, a.permission == Permission::Write))
            .collect();
        assert_eq!(
            actual,
            [
                ("worker", method, method, true),
                ("reviewer", method, method, true),
            ]
        );
    }
}

#[test]
fn finding_admission_does_not_change_phase_selected_roles() {
    for (method, role) in [
        ("work_claim", "worker"),
        ("work_claim", "reviewer"),
        ("review_record", "reviewer"),
        ("batch_release", "reviewer"),
        ("triage_orchestrate", "orchestrator"),
        ("work_submit", "worker"),
    ] {
        let actions = finding_actions(write_action(method, role));
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].role, role);
    }
}
