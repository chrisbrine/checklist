//! CL-640: a worker's `task_context` returns the project brief, applicable pins and
//! effective policy once with scoped versions, omits blocks whose versions the caller
//! passes back, refreshes changed ones and never lets a version authorize a write.

use super::eligibility_harness::{EligibilityHarness, find_action};
use super::*;
use checklist_domain::identity::encode_secret;
use checklist_domain::media_authoring::canonical_query_filter;
use checklist_store_identity::Credentials;

const SCHEMA: &str = include_str!("../../../../../contracts/project-context-versions.schema.json");
const EXAMPLE: &str = include_str!("../../../../../examples/project-context-versions.json");
const BLOCKS: [(&str, &str); 3] = [
    ("brief", "brief"),
    ("pins", "pinned_decisions"),
    ("policy", "policy"),
];

/// A long brief and four long pins, like a real project's context.
async fn seed_context(h: &EligibilityHarness) {
    sqlx::query(
        "UPDATE checklist.projects SET details=details||jsonb_build_object(
            'brief',repeat('Every change keeps owner views and the store contract unchanged. ',25),
            'brief_revision',1,'decisions_revision',1,
            'pinned_decisions',(SELECT jsonb_agg(jsonb_build_object('id','pin-'||n,'revision',1,
                'title','Fixture decision '||n,'task_kinds','[]'::jsonb,'tag_ids','[]'::jsonb,
                'body',repeat('A pinned owner decision that applies to every ticket. ',25)))
              FROM generate_series(1,4) n))
         WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}

async fn read(
    h: &EligibilityHarness,
    caller: &Credentials,
    task: &str,
    versions: Option<&Value>,
) -> Value {
    let mut url = h.url.join("v1/queries/task_context").unwrap();
    url.query_pairs_mut()
        .append_pair("project_id", PROJECT)
        .append_pair("task_id", task);
    if let Some(versions) = versions {
        let filter = canonical_query_filter(&json!({"context_versions":versions})).unwrap();
        url.query_pairs_mut()
            .append_pair("filter", &encode_secret(&filter));
    }
    let response = h
        .client
        .get(url)
        .bearer_auth(&caller.access_token)
        .send()
        .await
        .unwrap();
    let (status, text) = (response.status(), response.text().await.unwrap());
    assert_eq!(status, StatusCode::OK, "{text}");
    serde_json::from_str::<Value>(&text).unwrap()["data"].clone()
}

/// The project block matches the contract, and the contract refuses a listed block.
fn assert_contract(context: &Value) {
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    let validator = jsonschema::draft202012::options().build(&schema).unwrap();
    validator.validate(&context["project"]).unwrap();
    let example: Value = serde_json::from_str(EXAMPLE).unwrap();
    validator.validate(&example).unwrap();
    let mut listed = example;
    listed["policy"] = json!({});
    assert!(
        !validator.is_valid(&listed),
        "an unchanged block must be omitted"
    );
}

fn versions(context: &Value) -> Value {
    context["project"]["context_versions"].clone()
}

fn unchanged(context: &Value) -> Value {
    context["project"]["unchanged"].clone()
}

/// A warm reply with the caller's cached blocks restored, without the per-read cursor.
fn restored(warm: &Value, cache: &Value) -> Value {
    let mut value = warm.clone();
    for field in unchanged(warm).as_array().unwrap() {
        let field = field.as_str().unwrap();
        value["project"][field] = cache["project"][field].clone();
    }
    comparable(&value)
}

fn normalize_changes_continuation(reply: &mut Value) {
    let cont = reply
        .get_mut("changes_continuation")
        .and_then(Value::as_object_mut)
        .expect("task_context must include changes_continuation");
    assert_eq!(cont.get("available"), Some(&json!(true)), "{cont:?}");
    assert_eq!(cont.get("origin"), Some(&json!("task_context")), "{cont:?}");
    let cursor = cont
        .remove("cursor")
        .and_then(|v| v.as_str().map(str::to_owned))
        .expect("changes_continuation.cursor");
    assert!(!cursor.is_empty());
    assert!(
        cont.remove("snapshot_at")
            .and_then(|v| v.as_str().map(str::to_owned))
            .is_some_and(|s| !s.is_empty())
    );
    for key in ["arguments", "resume_arguments"] {
        let args = cont
            .get_mut(key)
            .and_then(Value::as_object_mut)
            .expect("continuation arguments");
        assert_eq!(args.remove("cursor"), Some(json!(cursor)), "{key}");
    }
}

fn comparable(context: &Value) -> Value {
    let mut value = context.clone();
    normalize_changes_continuation(&mut value);
    let object = value.as_object_mut().unwrap();
    object.remove("direction_cursor");
    let project = object["project"].as_object_mut().unwrap();
    project.remove("unchanged");
    project.remove("context_versions");
    value
}

#[checklist_test_pg::pg_test]
async fn warm_reads_omit_unchanged_context_and_match_cold_reads() {
    let h = EligibilityHarness::new().await;
    seed_context(&h).await;
    let task = h.create_ticket("queued", "ready", "First").await;
    let cold = read(&h, &h.worker_a, &task, None).await;
    for (name, field) in BLOCKS {
        assert!(
            cold["project"][field].is_string()
                || cold["project"][field].is_array()
                || cold["project"][field].is_object(),
            "{field}"
        );
        assert!(versions(&cold)[name].is_string(), "{name}");
    }
    assert!(cold["project"].get("unchanged").is_none());
    assert_eq!(
        cold["project"]["pinned_decisions"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let warm = read(&h, &h.worker_a, &task, Some(&versions(&cold))).await;
    assert_eq!(
        unchanged(&warm),
        json!(["brief", "pinned_decisions", "policy"])
    );
    for (_, field) in BLOCKS {
        assert!(warm["project"].get(field).is_none(), "{field}");
    }
    assert_eq!(restored(&warm, &cold), comparable(&cold));
    assert_contract(&warm);
    let (cold_bytes, warm_bytes) = (cold.to_string().len(), warm.to_string().len());
    println!(
        "CL640_CONTEXT {}",
        json!({"case":"warm","cold_bytes":cold_bytes,"warm_bytes":warm_bytes,
        "saved":((1.0 - warm_bytes as f64 / cold_bytes as f64) * 1000.0).round() / 1000.0})
    );
    assert!(warm_bytes * 2 < cold_bytes, "{warm_bytes} vs {cold_bytes}");
    let sibling = h
        .create_ticket("queued", "ready", "Sibling of the same kind")
        .await;
    let reused = read(&h, &h.worker_a, &sibling, Some(&versions(&cold))).await;
    assert_eq!(
        unchanged(&reused),
        json!(["brief", "pinned_decisions", "policy"])
    );
    let sibling_cold = read(&h, &h.worker_a, &sibling, None).await;
    assert_eq!(restored(&reused, &cold), comparable(&sibling_cold));
}

/// After `change`, a read with the old versions returns exactly the changed blocks, equal
/// to a cold read's, and keeps the others omitted.
async fn assert_refreshes(h: &EligibilityHarness, task: &str, old: &Value, changed: &[&str]) {
    let warm = read(h, &h.worker_a, task, Some(old)).await;
    let cold = read(h, &h.worker_a, task, None).await;
    assert_contract(&warm);
    assert_contract(&cold);
    for (_, field) in BLOCKS {
        let sent = changed.contains(&field);
        assert_eq!(
            warm["project"].get(field).is_some(),
            sent,
            "{field}: {warm}"
        );
        if sent {
            assert_eq!(warm["project"][field], cold["project"][field], "{field}");
        }
    }
    assert_eq!(restored(&warm, &cold), comparable(&cold));
}

#[checklist_test_pg::pg_test]
async fn changed_content_kind_or_caller_refresh_the_affected_blocks() {
    let h = EligibilityHarness::new().await;
    seed_context(&h).await;
    let task = h.create_ticket("queued", "ready", "Invalidated").await;
    let old = versions(&read(&h, &h.worker_a, &task, None).await);
    let pool = &h.fixture.pool;
    let update = |sql: &'static str| sqlx::query(sql).bind(PROJECT);
    update("UPDATE checklist.projects SET details=details||'{\"brief\":\"A new brief\",\"brief_revision\":2}' WHERE id=$1")
        .execute(pool).await.unwrap();
    assert_refreshes(&h, &task, &old, &["brief"]).await;
    let old = versions(&read(&h, &h.worker_a, &task, None).await);
    update("UPDATE checklist.projects SET details=jsonb_set(details,'{pinned_decisions,0,body}','\"Changed pin\"') WHERE id=$1")
        .execute(pool).await.unwrap();
    assert_refreshes(&h, &task, &old, &["pinned_decisions"]).await;
    let old = versions(&read(&h, &h.worker_a, &task, None).await);
    update(
        "UPDATE checklist.projects SET policy_revision=policy_revision+1,
        details=jsonb_set(details,'{policy,required_gates}','[\"review\",\"qa\"]') WHERE id=$1",
    )
    .execute(pool)
    .await
    .unwrap();
    assert_refreshes(&h, &task, &old, &["policy"]).await;
    let bug = h.create_ticket_kind("queued", "ready", "Bug", "bug").await;
    let work_versions = versions(&read(&h, &h.worker_a, &task, None).await);
    assert_refreshes(
        &h,
        &bug,
        &work_versions,
        &["brief", "pinned_decisions", "policy"],
    )
    .await;
    let other = read(
        &h,
        &h.worker_b,
        &task,
        Some(&versions(&read(&h, &h.worker_a, &task, None).await)),
    )
    .await;
    assert_eq!(
        unchanged(&other),
        json!([]),
        "another caller's versions never apply"
    );
    let forged = json!({"brief":"forged","pins":versions(&other)["brief"],"policy":""});
    assert_eq!(
        unchanged(&read(&h, &h.worker_a, &task, Some(&forged)).await),
        json!([])
    );
}

#[checklist_test_pg::pg_test]
async fn an_old_context_version_never_authorizes_a_write() {
    let h = EligibilityHarness::new().await;
    seed_context(&h).await;
    let task = h.create_ticket("review", "ready", "Guarded").await;
    h.seed_open_manifest_and_review(&task, "historical-author")
        .await;
    let reviewer = &h.worker_b;
    let cold = read(&h, reviewer, &task, None).await;
    let warm = read(&h, reviewer, &task, Some(&versions(&cold))).await;
    let mut claim = find_action(&warm, "claim_pending_review")["arguments"].clone();
    for (name, _) in BLOCKS {
        claim["direction_cursor"] = versions(&cold)[name].clone();
        let code = h.error_code(reviewer, "work_claim", &claim).await;
        assert_eq!(code, "CURSOR_RESET", "{name}");
    }
    let pin = "UPDATE checklist.projects
        SET details=jsonb_set(details,'{pinned_decisions,1,body}','\"New rule\"') WHERE id=$1";
    sqlx::query(pin)
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    claim["direction_cursor"] = warm["direction_cursor"].clone();
    let code = h.error_code(reviewer, "work_claim", &claim).await;
    assert_eq!(code, "CURSOR_RESET", "a cursor from before the change");
    let fresh = read(&h, reviewer, &task, Some(&versions(&cold))).await;
    assert_eq!(unchanged(&fresh), json!(["brief", "policy"]));
    assert_eq!(fresh["project"]["pinned_decisions"][1]["body"], "New rule");
    claim["direction_cursor"] = fresh["direction_cursor"].clone();
    let claimed = h.ok(reviewer, "work_claim", &claim).await;
    assert_eq!(claimed["phase"], "review");
}

#[checklist_test_pg::pg_test]
async fn a_policy_change_needs_the_current_policy_before_a_claim() {
    let h = EligibilityHarness::new().await;
    seed_context(&h).await;
    let task = h.create_ticket("queued", "ready", "Policy guarded").await;
    let cold = read(&h, &h.worker_a, &task, None).await;
    let claim = find_action(&cold, "claim_work")["arguments"].clone();
    let policy = "UPDATE checklist.projects SET policy_revision=policy_revision+1,
        details=jsonb_set(details,'{policy,release_set_holds}','false') WHERE id=$1";
    sqlx::query(policy)
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let code = h.error_code(&h.worker_a, "work_claim", &claim).await;
    assert_eq!(code, "POLICY_CHANGED");
    let current = read(&h, &h.worker_a, &task, Some(&versions(&cold))).await;
    assert_eq!(unchanged(&current), json!(["brief", "pinned_decisions"]));
    assert_eq!(current["project"]["policy"]["release_set_holds"], false);
    let claim = &find_action(&current, "claim_work")["arguments"];
    let claimed = h.ok(&h.worker_a, "work_claim", claim).await;
    assert_eq!(claimed["task"]["status_category"], "active");
}

#[checklist_test_pg::pg_test]
async fn owner_reads_take_no_context_versions_and_keep_their_reply() {
    let h = EligibilityHarness::new().await;
    seed_context(&h).await;
    let task = h.create_ticket("queued", "ready", "Owner view").await;
    let owner = &h.fixture.owner;
    let without_cursor = |mut reply: Value| {
        normalize_changes_continuation(&mut reply);
        reply.as_object_mut().unwrap().remove("direction_cursor");
        reply
    };
    let plain = without_cursor(read(&h, owner, &task, None).await);
    assert!(
        plain.get("project").is_none(),
        "owner summary has no worker project block"
    );
    assert!(!plain.to_string().contains("context_versions"), "{plain}");
    let worker_versions = versions(&read(&h, &h.worker_a, &task, None).await);
    let passed = without_cursor(read(&h, owner, &task, Some(&worker_versions)).await);
    assert_eq!(passed, plain, "an owner read ignores context_versions");
}
