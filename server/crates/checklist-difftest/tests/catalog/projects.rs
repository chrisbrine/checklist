use super::*;
use std::time::Duration;

const SAVE_CONTEXT: &str = "project_settings_save";

const READS: &[(&str, &str)] = &[
    ("project_list", "project_list"),
    ("project_resolve", "project_resolve"),
    ("project_settings_get", "settings_read"),
    ("taxonomy_get", "taxonomy_get"),
    ("task_list", "task_list"),
    ("task_get", "task_get"),
    ("task_context", "task_context"),
    ("attachment_list", "attachment_list"),
    ("epic_list", "epic_list"),
    ("triage_list", "triage_list"),
    ("relation_list", "relation_list"),
    ("policy_get", "policy_get"),
];

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2 scoped project reads"
)]
async fn project_readers_reach_each_scoped_route() {
    let server = Assembly::start().await;
    let caps: Vec<_> = READS.iter().map(|(_, cap)| *cap).collect();
    let (key, machine) = server.machine(&caps).await;
    let task = catalog_ticket(&server, "Synthetic project read").await;
    for roles in [&["reviewer"][..], &["worker", "reviewer"][..]] {
        for (method, capability) in READS {
            let label = format!("project-read-{}-{method}", roles[0]);
            let mut attested = binding(roles[0], &label, &[*capability]);
            attested
                .roles
                .extend(roles.iter().map(|role| (*role).to_owned()));
            let caller = server.enroll(&machine, &key, &attested).await;
            assert_project_read(&server, &caller, method, &task).await;
        }
    }
}

async fn assert_project_read(server: &Assembly, caller: &Credentials, method: &str, task: &Value) {
    let access = &caller.access_token;
    assert!(
        direct_catalog(server, access).await.contains_key(method),
        "{method}"
    );
    let mut arguments = json!({"project_id":PROJECT});
    if matches!(method, "project_list" | "project_resolve") {
        arguments = json!({});
    } else if matches!(
        method,
        "task_get" | "task_context" | "relation_list" | "attachment_list"
    ) {
        arguments["task_id"] = task.clone();
    }
    let reply = catalog_tool(server, caller, method, arguments.clone()).await;
    assert_eq!(reply["result"]["isError"], false, "{method}: {reply}");
    if !matches!(method, "project_list" | "project_resolve") {
        arguments["project_id"] = json!(OTHER_PROJECT);
        assert_assembled_refusal(server, access, method, arguments, "FORBIDDEN").await;
    }
    super::support::assert_admitted_refusal(
        server,
        caller,
        "task_edit",
        json!({"project_id":PROJECT,"task_id":task}),
        "FORBIDDEN",
    )
    .await;
}

#[tokio::test]
#[cfg_attr(not(feature = "assembled-3i"), ignore = "needs L2 alias discovery")]
async fn project_discovery_keeps_typed_aliases_internal() {
    let server = Assembly::start().await;
    let caps = [
        "epic_edit",
        "triage_edit",
        "triage_create",
        "group_membership",
    ];
    let (key, machine) = server.machine(&caps).await;
    let caller = server
        .enroll(&machine, &key, &binding("worker", "project-aliases", &caps))
        .await;
    let catalog = direct_catalog(&server, &caller.access_token).await;
    for public in caps {
        assert!(catalog.contains_key(public), "{public}");
    }
    for alias in ["group_edit", "triage_save", "triage_membership"] {
        assert!(!catalog.contains_key(alias), "{alias}");
        assert_assembled_refusal(
            &server,
            &caller.access_token,
            alias,
            json!({"project_id":PROJECT}),
            "TOOL_UNAVAILABLE",
        )
        .await;
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: PostgreSQL and HTTPS"
)]
async fn diagnostics_summary_keeps_installation_totals_out_of_agent_scope() {
    let server = Assembly::start().await;
    let caps = ["diagnostics_summary"];
    let (key, machine) = server.machine(&caps).await;
    let caller = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "diagnostics-summary", &caps),
        )
        .await;
    set_agent_rule_switch(&server, "allowed").await;
    let reply = catalog_tool(
        &server,
        &caller,
        "diagnostics_summary",
        json!({"project_id":PROJECT}),
    )
    .await;
    let counts = &reply["result"]["structuredContent"]["record_counts"];
    assert_eq!(counts["project"], 1);
    assert!(counts.get("command_receipt").is_none());
    let (_, owner) = json_response(
        server.get("/v1/queries/diagnostics_summary", &server.db.owner),
        StatusCode::OK,
    )
    .await;
    assert!(owner["data"]["record_counts"]["command_receipt"].is_number());
    let path = "/v1/queries/diagnostics_summary";
    let (_, scoped) = json_response(
        server.get_query(path, &caller, &[("project_id", PROJECT)]),
        StatusCode::OK,
    )
    .await;
    assert_eq!(&scoped["data"]["record_counts"], counts);
    json_response(
        server.get_query(path, &caller, &[("project_id", OTHER_PROJECT)]),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_assembled_refusal(
        &server,
        &caller.access_token,
        "diagnostics_summary",
        json!({"project_id":OTHER_PROJECT}),
        "FORBIDDEN",
    )
    .await;
    set_agent_rule_switch(&server, "owner_only").await;
    assert_assembled_refusal(
        &server,
        &caller.access_token,
        "diagnostics_summary",
        json!({"project_id":PROJECT}),
        "FORBIDDEN",
    )
    .await;
}

async fn set_agent_rule_switch(server: &Assembly, rule: &str) {
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes=$2 WHERE id=$1")
        .bind(PROJECT)
        .bind(rule)
        .execute(&server.db.pool)
        .await
        .unwrap();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: scoped command and replay"
)]
async fn settings_save_replays_one_revision_and_preserves_the_owner_switch() {
    let server = Assembly::start().await;
    let tool = "project_settings_save";
    let caps = [tool];
    let (key, machine) = server.machine(&caps).await;
    let caller = server
        .enroll(&machine, &key, &binding("worker", "atomic-settings", &caps))
        .await;
    set_agent_rule_switch(&server, "allowed").await;
    let original = settings_row(&server).await;
    let issued = server.mint(&caller).await;
    let args = json!({"project_id":PROJECT, "expected_revision":original.0,
        "name":"Synthetic changed project"});
    let post = |proof| {
        support::metadata_tool(
            &server,
            &caller.access_token,
            tool,
            issued.id,
            proof,
            args.clone(),
        )
    };
    let (_, first) = json_response(post(Some(&issued.proof)), StatusCode::OK).await;
    assert_eq!(first["result"]["isError"], false, "{first}");
    let (_, replay) = json_response(post(None), StatusCode::OK).await;
    assert_eq!(replay["result"], first["result"]);
    let saved = settings_row(&server).await;
    assert_eq!(
        saved,
        (original.0 + 1, original.1 + 1, "allowed".to_owned())
    );
    let switch = json!({"project_id":PROJECT, "expected_revision":saved.0,
        "name":"Must not save", "policy":{"agent_rule_changes":"owner_only"},
        "reason":"Synthetic disallowed switch"});
    let denied = server.mint(&caller).await;
    let (_, refused) = json_response(
        support::metadata_tool(
            &server,
            &caller.access_token,
            tool,
            denied.id,
            Some(&denied.proof),
            switch,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"],
        "HUMAN_CHANNEL_REQUIRED"
    );
    assert_eq!(settings_row(&server).await, saved);
}

async fn settings_row(server: &Assembly) -> (i64, i64, String) {
    sqlx::query_as(
        "SELECT revision,settings_revision,agent_rule_changes FROM checklist.projects WHERE id=$1",
    )
    .bind(PROJECT)
    .fetch_one(&server.db.pool)
    .await
    .unwrap()
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: settings work and notices"
)]
async fn settings_brief_notices_every_active_ticket_across_pages() {
    let (server, caller) = settings_notice_fixture(1).await;
    let before = context_row(&server).await;
    let args = json!({"project_id":PROJECT,"expected_revision":before.0,"brief":"Updated brief"});
    let edit = server.mint(&caller).await;
    let refused = context_command(
        &server,
        &caller,
        &edit,
        Some(&edit.proof),
        "project_edit",
        args.clone(),
    )
    .await;
    assert_eq!(refused["error"]["code"], "CONTEXT_CHANGE_UNAVAILABLE");
    assert_eq!(context_row(&server).await, before);
    let admission = server.mint(&caller).await;
    let saved = context_command(
        &server,
        &caller,
        &admission,
        Some(&admission.proof),
        SAVE_CONTEXT,
        args,
    )
    .await;
    assert_eq!(saved["command_outcome"], "succeeded", "{saved}");
    let after = context_row(&server).await;
    assert_eq!(
        (after.0, after.1, after.2),
        (before.0 + 1, before.1 + 1, before.2 + 1)
    );
    assert_eq!(after.3["brief"], "Updated brief");
    let expected = std::iter::once("context-a-001".to_owned())
        .chain(work_notice_ids())
        .chain(std::iter::once("context-c-untagged".to_owned()));
    wait_for_context_notice(&server, "complete").await;
    assert_notice_rows(&server, &caller, expected).await;
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: settings work and notices"
)]
async fn settings_pins_notify_only_matching_active_tickets_across_pages() {
    // The first cursor page contains no matching tickets.
    let (server, caller) = settings_notice_fixture(128).await;
    let admission = server.mint(&caller).await;
    let before = context_row(&server).await;
    let args = json!({"project_id":PROJECT, "expected_revision":before.0,
        "pinned_decisions":[{"body":"Only tagged work","task_kinds":["work"],"tag_ids":["context-tag"]}]});
    let saved = context_command(
        &server,
        &caller,
        &admission,
        Some(&admission.proof),
        SAVE_CONTEXT,
        args.clone(),
    )
    .await;
    assert_eq!(saved["command_outcome"], "succeeded", "{saved}");
    assert_eq!(saved["data"]["pinned_decisions"][0]["origin"], "agent");
    let replay = context_command(&server, &caller, &admission, None, SAVE_CONTEXT, args).await;
    for key in ["command_id", "operation_id", "command_outcome", "data"] {
        assert_eq!(replay[key], saved[key], "{key}");
    }
    let after = context_row(&server).await;
    assert_eq!(
        (after.0, after.1, after.2),
        (before.0 + 1, before.1 + 1, before.2 + 1)
    );
    wait_for_context_notice(&server, "complete").await;
    assert_notice_rows(&server, &caller, work_notice_ids()).await;
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: settings work and notices"
)]
async fn settings_late_notice_failure_retries_the_saved_edit() {
    let (mut server, caller) = settings_notice_fixture(0).await;
    sqlx::raw_sql(
        "CREATE FUNCTION checklist.fixture_skip_late_notice() RETURNS trigger LANGUAGE plpgsql AS $$
          BEGIN IF NEW.task_id='context-b-127' THEN RETURN NULL; END IF; RETURN NEW; END; $$;
         CREATE TRIGGER fixture_skip_late_notice BEFORE INSERT ON checklist.messages
         FOR EACH ROW EXECUTE FUNCTION checklist.fixture_skip_late_notice();",
    )
    .execute(&server.db.pool)
    .await
    .unwrap();
    let before = context_row(&server).await;
    let admission = server.mint(&caller).await;
    let args = json!({"project_id":PROJECT,"expected_revision":before.0,"brief":"Durable brief"});
    let saved = context_command(
        &server,
        &caller,
        &admission,
        Some(&admission.proof),
        SAVE_CONTEXT,
        args,
    )
    .await;
    assert_eq!(saved["command_outcome"], "succeeded", "{saved}");
    wait_for_context_notice(&server, "ready_to_retry").await;
    server.stop_http();
    let after = context_row(&server).await;
    assert_eq!(
        (after.0, after.1, after.2),
        (before.0 + 1, before.1 + 1, before.2 + 1)
    );
    assert_eq!(after.3["brief"], "Durable brief");
    assert_notice_rows(&server, &caller, work_notice_ids().take(96)).await;
    sqlx::query("DROP TRIGGER fixture_skip_late_notice ON checklist.messages")
        .execute(&server.db.pool)
        .await
        .unwrap();
    server.restart_http_in_place().await;
    wait_for_context_notice(&server, "complete").await;
    assert_notice_rows(
        &server,
        &caller,
        work_notice_ids().chain(std::iter::once("context-c-untagged".to_owned())),
    )
    .await;
    assert_eq!(context_row(&server).await, after);
    let retained: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_revisions
         WHERE project_id=$1 AND family='project_context_revision'",
    )
    .bind(PROJECT)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(retained, 1);
}

fn work_notice_ids() -> impl Iterator<Item = String> {
    (1..=129).map(|number| format!("context-b-{number:03}"))
}

async fn context_command(
    server: &Assembly,
    caller: &Credentials,
    admission: &assembly::Admission,
    proof: Option<&str>,
    method: &str,
    args: Value,
) -> Value {
    let (_, reply) = json_response(
        support::metadata_tool(
            server,
            &caller.access_token,
            method,
            admission.id,
            proof,
            args,
        ),
        StatusCode::OK,
    )
    .await;
    let result = &reply["result"]["structuredContent"];
    if result["command_outcome"] == "accepted" {
        server
            .wait_for_terminal(caller, Some(PROJECT), result)
            .await
    } else {
        result.clone()
    }
}

async fn context_row(server: &Assembly) -> (i64, i64, i64, Value) {
    sqlx::query_as(
        "SELECT revision,settings_revision,context_revision,details FROM checklist.projects WHERE id=$1",
    )
    .bind(PROJECT)
    .fetch_one(&server.db.pool)
    .await
    .unwrap()
}

async fn wait_for_context_notice(server: &Assembly, state: &str) {
    tokio::time::timeout(Duration::from_secs(65), async {
        while !context_notice_reached(server, state).await {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("context notice worker did not reach {state}"));
}

async fn context_notice_reached(server: &Assembly, state: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (
           SELECT FROM checklist.worker_jobs WHERE project_id=$1
             AND kind='project_context_notice'
             AND CASE WHEN $2='ready_to_retry'
                 THEN state='ready' AND last_error_code IS NOT NULL
                 ELSE state=$2 END
         )",
    )
    .bind(PROJECT)
    .bind(state)
    .fetch_one(&server.db.pool)
    .await
    .unwrap()
}

async fn assert_notice_rows(
    server: &Assembly,
    caller: &Credentials,
    expected: impl Iterator<Item = String>,
) {
    let messages: Vec<(String, bool)> = sqlx::query_as(
        "SELECT task_id::text, COALESCE(author_session_id=$2 AND origin='agent'
            AND kind='note' AND NOT requires_action AND pickup_pending, false)
         FROM checklist.messages WHERE project_id=$1 ORDER BY task_id",
    )
    .bind(PROJECT)
    .bind(&caller.issuer_id)
    .fetch_all(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(messages, expected.map(|id| (id, true)).collect::<Vec<_>>());
}

async fn settings_notice_fixture(other_active: i32) -> (Assembly, Credentials) {
    let server = Assembly::start().await;
    let caps = ["project_edit", SAVE_CONTEXT];
    let (key, machine) = server.machine(&caps).await;
    let caller = server
        .enroll(&machine, &key, &binding("worker", "context-notices", &caps))
        .await;
    set_agent_rule_switch(&server, "allowed").await;
    let db = &server.db.pool;
    sqlx::query(
        "WITH epic AS (
            INSERT INTO checklist.epics(project_id,id,key,revision,name)
            VALUES($1,'ctx-epic','CTX-E1',1,'Context notices')
         ), status AS (
            INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
            VALUES($1,'ctx-active',1,'Active','active',1),($1,'ctx-queued',1,'Queued','queued',2)
         )
         INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,
             readiness,archived,trashed,purged)
         SELECT $1,id,id,1,'ctx-epic',status,id,kind,'ready',archived,trashed,purged FROM (
             SELECT 'context-a-' || lpad(n::text,3,'0'),'bug','ctx-active',false,false,false
             FROM generate_series(1,$2) AS n
             UNION ALL SELECT 'context-b-' || lpad(n::text,3,'0'),'work','ctx-active',false,false,false
             FROM generate_series(1,129) AS n
             UNION ALL VALUES ('context-c-untagged','work','ctx-active',false,false,false),
                 ('context-inactive-queued','work','ctx-queued',false,false,false),
                 ('context-inactive-archived','work','ctx-active',true,false,false),
                 ('context-inactive-trashed','work','ctx-active',false,true,false),
                 ('context-inactive-purged','work','ctx-active',false,false,true)
         ) AS candidates(id,kind,status,archived,trashed,purged) ORDER BY id",
    )
    .bind(PROJECT)
    .bind(other_active)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "WITH tag AS (
             INSERT INTO checklist.tags(project_id,id,revision,name,sort_order)
             VALUES($1,'context-tag',1,'Context',1)
         )
         INSERT INTO checklist.ticket_tags(project_id,ticket_id,tag_id)
         SELECT project_id,id,'context-tag' FROM checklist.tickets WHERE project_id=$1
           AND (id LIKE 'context-b-%' OR id='context-a-001' OR id LIKE 'context-inactive-%')",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    (server, caller)
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: PostgreSQL and HTTPS"
)]
async fn retained_source_execution_is_project_scoped_and_redacts_local_paths() {
    let server = Assembly::start().await;
    let caps = ["source_execution_get"];
    let (key, machine) = server.machine(&caps).await;
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,state,details)
        VALUES('source-fixture',$1,'source_execution',1,'succeeded',$2)",
    )
    .bind(PROJECT)
    .bind(json!({"output_path":"synthetic/output","working_directory":"synthetic/work"}))
    .execute(&server.db.pool)
    .await
    .unwrap();
    for role in ["worker", "reviewer"] {
        let caller = server
            .enroll(&machine, &key, &binding(role, role, &caps))
            .await;
        let tool = "source_execution_get";
        let mut args = json!({"project_id":PROJECT,"execution_id":"source-fixture"});
        let reply = catalog_tool(&server, &caller, tool, args.clone()).await;
        let data = &reply["result"]["structuredContent"];
        assert_eq!(data["id"], "source-fixture");
        assert!(data.get("output_path").is_none());
        assert!(data.get("working_directory").is_none());
        let path = "/v1/queries/source_execution_get";
        let (_, http) = json_response(
            server.get_query(
                path,
                &caller,
                &[("project_id", PROJECT), ("execution_id", "source-fixture")],
            ),
            StatusCode::OK,
        )
        .await;
        assert_eq!(&http["data"], data);
        json_response(
            server.get_query(
                path,
                &caller,
                &[
                    ("project_id", OTHER_PROJECT),
                    ("execution_id", "source-fixture"),
                ],
            ),
            StatusCode::FORBIDDEN,
        )
        .await;
        args["project_id"] = json!(OTHER_PROJECT);
        assert_assembled_refusal(&server, &caller.access_token, tool, args, "FORBIDDEN").await;
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: PostgreSQL and command admission"
)]
async fn reviewer_capture_uses_its_grant_for_admission_and_replay() {
    let server = Assembly::start().await;
    let caps = ["task_create"];
    let (key, machine) = server.machine(&caps).await;
    let caller = server
        .enroll(
            &machine,
            &key,
            &binding("reviewer", "reviewer-capture", &caps),
        )
        .await;
    let epic = super::support::catalog_epic(&server, "Capture Epic").await;
    let args = json!({"title":"Reviewer capture","epic_id":epic});
    let admission = server.mint(&caller).await;
    let (_, captured) = json_response(
        server.command("task_create", Some(PROJECT), &args, &caller, &admission),
        StatusCode::OK,
    )
    .await;
    assert_eq!(captured["data"]["epic_id"], epic);
    assert_eq!(captured["data"]["title"], "Reviewer capture");
    let (_, replay) = json_response(
        server.command("task_create", Some(PROJECT), &args, &caller, &admission),
        StatusCode::OK,
    )
    .await;
    assert_eq!(replay["data"]["id"], captured["data"]["id"]);
    sqlx::query("UPDATE checklist.project_grants SET capabilities='[]' WHERE issuer_id=$1 AND project_id=$2")
        .bind(&caller.issuer_id).bind(PROJECT).execute(&server.db.pool).await.unwrap();
    json_response(
        server.command("task_create", Some(PROJECT), &args, &caller, &admission),
        StatusCode::FORBIDDEN,
    )
    .await;
}
