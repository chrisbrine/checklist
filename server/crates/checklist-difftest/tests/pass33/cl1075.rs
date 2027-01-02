//! Paired authenticated MCP reads on a disposable PG19 board.
use super::harness::{Mcp, OTHER_PROJECT, PROJECT, Pass33Env, TRIAGE_A, Value, json};
use std::time::Instant;

const SUMMARY: &str = "summary_v1";

#[checklist_test_pg::pg_test]
async fn cl1075_routine_reads() {
    let (env, mut client, mut other) = Pass33Env::new_pair().await;
    seed(&env, &mut client).await;
    let keys = (6..16).map(|n| format!("SHARED-{n}")).collect::<Vec<_>>();
    let cases = [
        ("task_list", json!({"keys":keys}), 2),
        ("epic_list", json!({"limit":16}), 4),
        (
            "task_find_related",
            json!({"title":"Restore connectivity after wake", "limit":12}),
            20,
        ),
        ("triage_outcome", json!({"triage_id":TRIAGE_A}), 12),
    ];
    for (name, mut args, kib) in cases {
        args["project_id"] = json!(PROJECT);
        measure(&env, &mut client, name, args, kib * 1024).await;
    }
    boundaries(&env, &mut client, &mut other).await;
    verify_scope(&env, &mut client).await;
}

async fn seed(env: &Pass33Env, client: &mut Mcp) {
    let pool = &env.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        SELECT $1,md5(i::text)::uuid::text,'SHARED-E'||i,1,'Workspace and connectivity'
        FROM generate_series(2,16) i",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets
        (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
        SELECT $1,md5(('ticket'||i))::uuid::text,'SHARED-'||i,1,md5((2+i%15)::text)::uuid::text,
        CASE WHEN i=10 THEN 'blocked' ELSE 'queued' END,
        CASE WHEN i<=17 THEN 'Restore connectivity after wake on a quiet workspace ' ELSE 'Other ' END||i,
        repeat('Test brief for private workspace. ',9),'work','normal','ready',
        jsonb_build_object('acceptance_revision',1,'acceptance',
        to_jsonb(array_fill(repeat('Restore connectivity after wake. ',7),ARRAY[5])))
        FROM generate_series(6,481) i").bind(PROJECT).execute(pool).await.unwrap();
    env.ok(
        client,
        "triage_orchestrate",
        json!({"project_id":PROJECT,"action":"start",
        "triage_id":TRIAGE_A,"expected_revision":1}),
    )
    .await;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM checklist.tickets WHERE project_id=$1
        ORDER BY storage_order OFFSET 5 LIMIT 10",
    )
    .bind(PROJECT)
    .fetch_all(pool)
    .await
    .unwrap();
    for id in ids {
        env.add_to_triage(client, PROJECT, TRIAGE_A, &id).await;
    }
}

#[derive(Default)]
struct Samples {
    us: Vec<u128>,
    bytes: Vec<usize>,
}

impl Samples {
    async fn read(&mut self, env: &Pass33Env, client: &mut Mcp, name: &str, args: Value) -> Value {
        let start = Instant::now();
        let result = env.ok(client, name, args).await;
        self.us.push(start.elapsed().as_micros());
        self.bytes.push(serde_json::to_vec(&result).unwrap().len());
        result
    }
    fn report(&mut self, name: &str, mode: &str) {
        self.us.sort_unstable();
        self.bytes.sort_unstable();
        eprintln!(
            "{name} {mode} calls={} us p50={} p95={} bytes p50={} p95={} max={}",
            self.us.len(),
            self.us[14],
            self.us[28],
            self.bytes[14],
            self.bytes[28],
            self.bytes[29]
        );
    }
}

async fn measure(env: &Pass33Env, client: &mut Mcp, name: &str, args: Value, budget: usize) {
    let mut small = args.clone();
    if name == "task_list" {
        small["fields"] = json!(["title", "status_name"]);
    } else {
        small["projection"] = json!(SUMMARY);
    }
    let mut a = Samples::default();
    let mut b = Samples::default();
    for n in 0..30 {
        let (full, short) = if n % 2 == 0 {
            (
                a.read(env, client, name, args.clone()).await,
                b.read(env, client, name, small.clone()).await,
            )
        } else {
            let short = b.read(env, client, name, small.clone()).await;
            (a.read(env, client, name, args.clone()).await, short)
        };
        compare(name, full, short);
    }
    a.report(name, "default");
    b.report(name, "narrow");
    assert!(b.bytes[29] <= budget);
}

fn compare(name: &str, full: Value, short: Value) {
    if name != "task_list" {
        assert_eq!(short["projection"], SUMMARY);
    }
    match name {
        "task_list" => check_rows(
            &full["tasks"],
            &short["tasks"],
            10,
            &["id", "key", "title", "status_name"],
        ),
        "epic_list" => {
            check_rows(
                &full["groups"],
                &short["groups"],
                16,
                &["id", "key", "name", "revision", "archived"],
            );
            let mut total = 0;
            for (a, b) in rows(&full["groups"]).iter().zip(rows(&short["groups"])) {
                assert_eq!(b["member_count"], rows(&a["members"]).len());
                total += rows(&a["members"]).len();
                assert!(b.get("members").is_none());
            }
            assert_eq!(total, 481);
        }
        "task_find_related" => compare_matches(&full, &short),
        _ => {
            assert_eq!(rows(&short["tickets"]).len(), 10);
            assert_ne!(short["summary"]["blocked"], 0);
            compare_outcome(full, short);
        }
    }
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn check_rows(full: &Value, summary: &Value, count: usize, fields: &[&str]) {
    assert_eq!(rows(full).len(), count);
    assert_eq!(rows(summary).len(), count);
    for (a, b) in rows(full).iter().zip(rows(summary)) {
        for field in fields {
            assert_eq!(a[field], b[field], "{field}");
        }
    }
}

pub(super) fn compare_outcome(mut full: Value, mut short: Value) {
    let tickets = short["tickets"].clone();
    for bucket in short["buckets"].as_object_mut().unwrap().values_mut() {
        for id in bucket.as_array_mut().unwrap() {
            *id = rows(&tickets)
                .iter()
                .find(|t| t["task_id"] == *id)
                .unwrap()
                .clone();
        }
    }
    strip_handles(&mut full);
    strip_handles(&mut short);
    short.as_object_mut().unwrap().remove("projection");
    assert_eq!(full, short);
}

async fn boundaries(env: &Pass33Env, client: &mut Mcp, other: &mut Mcp) {
    sqlx::query("UPDATE checklist.epics SET archived=true WHERE project_id=$1 AND key='SHARED-E2'")
        .bind(PROJECT)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    let mut args = json!({"project_id":PROJECT,"limit":1,"projection":SUMMARY});
    let first = env.ok(client, "epic_list", args.clone()).await;
    args["cursor"] = first["next_cursor"].clone();
    let next = env.ok(client, "epic_list", args.clone()).await;
    assert_eq!(next["groups"][0]["key"], "SHARED-E3");
    env.err(other, "epic_list", args.clone()).await;
    args["include_archived"] = json!(true);
    env.err(client, "epic_list", args.clone()).await;
    args.as_object_mut().unwrap().remove("cursor");
    args["key"] = json!("shared-e2");
    assert_eq!(
        env.ok(client, "epic_list", args).await["groups"][0]["archived"],
        true
    );
    let mut search = json!({"project_id":PROJECT,"projection":SUMMARY,"limit":3,"title":"Restore connectivity after wake"});
    let first = env.ok(client, "task_find_related", search.clone()).await;
    search["cursor"] = first["page"]["next_cursor"].clone();
    let next = env.ok(client, "task_find_related", search.clone()).await;
    assert_eq!(next["page"]["offset"], 3);
    env.err(other, "task_find_related", search.clone()).await;
    search.as_object_mut().unwrap().remove("projection");
    let expanded = env.ok(client, "task_find_related", search.clone()).await;
    check_rows(
        &expanded["candidates"],
        &next["candidates"],
        3,
        &["task_id", "current_status"],
    );
    search["project_id"] = json!(OTHER_PROJECT);
    env.err(client, "task_find_related", search).await;
}

fn compare_matches(full: &Value, short: &Value) {
    check_rows(
        &full["candidates"],
        &short["candidates"],
        12,
        &[
            "task_id",
            "key",
            "title",
            "current_status",
            "classification",
            "score",
            "classification_reason",
        ],
    );
    for key in [
        "summary",
        "query_summary",
        "automatic_actions",
        "relevant_decisions",
        "grants_authority",
    ] {
        assert_eq!(full[key], short[key]);
    }
    assert_eq!(short["grants_authority"], false);
    for (a, b) in rows(&full["candidates"])
        .iter()
        .zip(rows(&short["candidates"]))
    {
        let evidence = "matched_evidence";
        let acc = "acceptance_requirements";
        assert!(!rows(&a[evidence][acc]).is_empty());
        let items: Vec<_> = rows(&a[evidence][acc])
            .iter()
            .map(|r| json!({"item":r["item"]}))
            .collect();
        assert_eq!(rows(&b[evidence][acc]), items);
    }
}

fn strip_handles(data: &mut Value) {
    // Only the opaque notification handles and snapshot are minted per request.
    if let Some(items) = data
        .pointer_mut("/_checklist/pending_notes/items")
        .and_then(Value::as_array_mut)
    {
        for note in items {
            assert!(
                note.as_object_mut()
                    .unwrap()
                    .remove("notification_ref")
                    .unwrap()
                    .is_string()
            );
        }
    }
    assert!(
        data.as_object_mut()
            .unwrap()
            .remove("snapshot_cursor")
            .unwrap()
            .is_string()
    );
}

async fn verify_scope(env: &Pass33Env, client: &mut Mcp) {
    let mut restricted = env.mcp(&env.worker_beta_only);
    for (tool, mut args) in [
        ("epic_list", json!({})),
        (
            "task_find_related",
            json!({"title":"Restore connectivity after wake"}),
        ),
        ("triage_outcome", json!({"triage_id":TRIAGE_A})),
    ] {
        args["project_id"] = json!(PROJECT);
        args["projection"] = json!(SUMMARY);
        let refused = env.err(&mut restricted, tool, args.clone()).await;
        assert_eq!(refused["error"]["code"], "FORBIDDEN");
        args["projection"] = json!("unsupported");
        env.err(client, tool, args).await;
    }
    let selected = env
        .ok(
            client,
            "epic_list",
            json!({"project_id":PROJECT,"projection":SUMMARY,"key":"SHARED-E3"}),
        )
        .await;
    let group = &selected["groups"][0];
    let full = env
        .ok(
            client,
            "epic_list",
            json!({"project_id":PROJECT,"epic_id":group["id"]}),
        )
        .await;
    assert_eq!(
        group["member_count"],
        rows(&full["groups"][0]["members"]).len()
    );
}
