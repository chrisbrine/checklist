use super::*;

// Every Work family route has an explicit worker/reviewer expectation. Combined
// enrollment is the union; downstream phase/claim checks remain independent.
const WORK_TOOLS: &[(&str, bool, bool)] = &[
    ("work_health_get", true, true),
    ("work_health_respond", true, true),
    ("work_claim", true, true),
    ("work_checkpoint", true, true),
    ("work_release", true, true),
    ("work_takeover", true, true),
    ("work_recover", true, true),
    ("work_scope_adjust", true, true),
    ("work_handoff_offer", true, false),
    ("work_handoff", true, false),
    ("work_delegate", true, false),
    ("work_handoff_accept", true, false),
    ("work_child_accept", true, false),
    ("work_submit", true, false),
    ("task_complete", true, false),
    ("review_context", true, true),
    ("review_prepare", true, true),
    ("review_batch_inputs", true, true),
    ("review_request", true, false),
    ("review_record", false, true),
    ("review_draft_save", false, true),
    ("review_draft_submit", true, false),
    ("review_evidence_add", false, true),
    ("batch_list", true, true),
    ("batch_get", true, true),
    ("batch_prepare", true, true),
    ("batch_claim", true, true),
    ("batch_discard", true, false),
    ("batch_release", true, true),
    ("batch_submit", true, false),
    ("batch_review_record", false, true),
    ("batch_complete_passing", true, false),
    ("batch_retriage_remaining", true, false),
    ("finding_severity_set", true, true),
    ("finding_waive", true, true),
    ("release_set_complete", true, false),
];

#[checklist_test_pg::pg_test]
fn work_family_explicit_grants_cover_every_route() {
    for (role, column) in [("worker", 1), ("reviewer", 2), ("assistant", 3)] {
        let capabilities = checklist_api_registry::registry::catalog_capabilities(role);
        assert!(
            !capabilities.contains("review_request_get"),
            "{role}/internal request read"
        );
        for &(name, worker, reviewer) in WORK_TOOLS {
            let expected = match column {
                1 => worker,
                2 => reviewer,
                _ => false,
            };
            assert_eq!(capabilities.contains(name), expected, "{role}/{name}");
        }
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled scoped calls"
)]
async fn work_family_all_routes_obey_explicit_role_discovery() {
    let server = Assembly::start().await;
    let caps: Vec<_> = WORK_TOOLS.iter().map(|(name, _, _)| *name).collect();
    let (key, machine) = server.machine(&caps).await;
    for (label, roles) in [
        ("worker", &["worker"][..]),
        ("reviewer", &["reviewer"][..]),
        ("combined", &["worker", "reviewer"][..]),
    ] {
        let mut attested = binding(roles[0], &format!("work-family-{label}"), &caps);
        attested
            .roles
            .extend(roles.iter().map(|role| (*role).into()));
        let caller = server.enroll(&machine, &key, &attested).await;
        assert_work_discovery(&server, &caller, label, roles).await;
    }
}

async fn assert_work_discovery(
    server: &Assembly,
    caller: &Credentials,
    label: &str,
    roles: &[&str],
) {
    let catalog = direct_catalog(server, &caller.access_token).await;
    for &(name, worker, reviewer) in WORK_TOOLS {
        let granted =
            (roles.contains(&"worker") && worker) || (roles.contains(&"reviewer") && reviewer);
        assert_eq!(catalog.contains_key(name), granted, "{label}/{name}");
        let code = if granted {
            "INVALID_INPUT"
        } else {
            "FORBIDDEN"
        };
        assert_assembled_refusal(
            server,
            &caller.access_token,
            name,
            json!({"unknown_field":true}),
            code,
        )
        .await;
    }
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled scoped calls"
)]
async fn work_family_reader_calls_use_the_selected_project_grant() {
    let server = Assembly::start().await;
    let reads = foreign_work_reads();
    let caps = reads.each_ref().map(|(name, _)| *name);
    let (key, machine) = server.machine(&caps).await;
    for role in ["worker", "reviewer"] {
        let caller = server
            .enroll(
                &machine,
                &key,
                &binding(role, &format!("work-reads-{role}"), &caps),
            )
            .await;
        assert_foreign_work_reads(&server, &caller, &reads).await;
        let reply = catalog_tool(
            &server,
            &caller,
            "batch_list",
            json!({"project_id":PROJECT}),
        )
        .await;
        assert_eq!(reply["result"]["isError"], false, "{role}/batch_list");
        assert_eq!(reply["result"]["structuredContent"]["batches"], json!([]));
    }
}

async fn assert_foreign_work_reads(
    server: &Assembly,
    caller: &Credentials,
    reads: &[(&str, Value)],
) {
    for (method, selectors) in reads {
        let mut arguments = selectors.clone();
        arguments["project_id"] = json!(OTHER_PROJECT);
        assert_assembled_refusal(server, &caller.access_token, method, arguments, "FORBIDDEN")
            .await;
    }
}

fn foreign_work_reads() -> [(&'static str, Value); 6] {
    [
        ("task_context", json!({"task_id":"foreign-ticket"})),
        ("batch_get", json!({"batch_id":"foreign-batch"})),
        ("batch_list", json!({})),
        (
            "review_context",
            json!({"review_request_id":"foreign-review","task_id":"foreign-ticket",
                "target_manifest_id":"foreign-target","gate":"code"}),
        ),
        (
            "review_prepare",
            json!({
                "task_id":"foreign-ticket", "review_request_id":"foreign-review",
                "target_manifest_id":"foreign-target", "gate":"code", "provider":"codex",
            }),
        ),
        ("review_batch_inputs", json!({"triage_id":"foreign-triage"})),
    ]
}
