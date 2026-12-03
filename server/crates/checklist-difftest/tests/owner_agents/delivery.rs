use checklist_api::communication::{
    CommandArgs, decode_command_args, owner_write_composed, worker_write_composed,
};
use checklist_domain::identity::Audience;
use checklist_store_activity::{CursorKey, Start};
use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_runtime::identity::{ActivityAuthority, Mutation};
use serde_json::json;

use super::*;

pub(super) async fn signed_notes_recover_one_receipt_and_exact_ack_invalidates_on_live_and_replay()
{
    let f = Fixture::new().await;
    let session = f.session();
    let recipient = json!({"kind":"session","session_id":session});
    let path = ["v1", "agents", session, "received"];
    let grant = fixture::data(
        f.owner(&path, &[("project_id", PROJECT), ("limit", "1")])
            .send()
            .await
            .unwrap(),
    )
    .await;
    let generation = grant["send_target"]["recipient_generation"]
        .as_str()
        .unwrap();
    let sent = recover_owner_note(&f, &recipient, generation).await;
    let delivery = sent["deliveries"][0]["id"].as_str().unwrap();
    check_ticket_linked_notes(&f, &recipient, generation).await;
    check_acknowledgment_invalidation(&f, &path, delivery).await;
    check_worker_note(&f, &recipient).await;
    check_pickup(&f, &path).await;
    check_direction_and_stale_recipient(&f, &recipient, generation).await;
}

async fn recover_owner_note(f: &Fixture, recipient: &Value, generation: &str) -> Value {
    let service = &f.identity.service;
    let owner = &f.identity.owner.access_token;
    let session = f.session();
    let note = json!({"body":"Synthetic owner note","recipient":recipient,
        "expected_recipient_generation":generation});
    let signed_args =
        decode_command_args("message_send", &serde_json::to_vec(&note).unwrap()).unwrap();
    let tampered = json!({"body":"Changed owner note","recipient":recipient,
        "expected_recipient_generation":generation});
    let bad_args =
        decode_command_args("message_send", &serde_json::to_vec(&tampered).unwrap()).unwrap();
    let proof = identity_fixture::sign_command(
        &f.identity,
        "message_send",
        Some(PROJECT),
        signed_args.normalized(),
    )
    .await;
    assert_changed_note_refused(f, &bad_args, &proof).await;
    let sent = owner_write_composed(
        service,
        owner,
        Some(PROJECT),
        &signed_args,
        proof.mutation(),
        None,
    )
    .await
    .unwrap();
    let recovered = service
        .owner_receipt(owner, Some(PROJECT), proof.mutation().command_id)
        .await
        .unwrap();
    let retry = owner_write_composed(
        service,
        owner,
        Some(PROJECT),
        &signed_args,
        proof.mutation(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(sent, recovered);
    assert_eq!(sent, retry);
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(sent))) = sent.outcome
    else {
        panic!("signed note refused");
    };
    assert_eq!(sent["origin"], "human_ui");
    assert_eq!(sent["deliveries"][0]["recipient_session_id"], session);
    sent
}

async fn assert_changed_note_refused(
    f: &Fixture,
    bad_args: &CommandArgs<'_>,
    proof: &identity_fixture::Signed,
) {
    let service = &f.identity.service;
    let owner = &f.identity.owner.access_token;
    assert_eq!(
        owner_write_composed(
            service,
            owner,
            Some(PROJECT),
            bad_args,
            proof.mutation(),
            None
        )
        .await
        .unwrap_err()
        .code(),
        "OWNER_PROOF_REFUSED"
    );
}

async fn check_ticket_linked_notes(f: &Fixture, recipient: &Value, generation: &str) {
    let service = &f.identity.service;
    let owner = &f.identity.owner.access_token;
    let session = f.session();
    for (expected, ticket_status, body, failure) in [
        (generation, "active", "Ticket-linked control", None),
        (
            generation,
            "done",
            "Closed before send",
            Some("INVALID_TRANSITION"),
        ),
    ] {
        f.status("active").await;
        let linked = json!({"task_id":TASK,"body":body,"recipient":recipient,"expected_recipient_generation":expected});
        let linked =
            decode_command_args("message_send", &serde_json::to_vec(&linked).unwrap()).unwrap();
        let signed = identity_fixture::sign_command(
            &f.identity,
            "message_send",
            Some(PROJECT),
            linked.normalized(),
        )
        .await;
        f.status(ticket_status).await;
        let result = owner_write_composed(
            service,
            owner,
            Some(PROJECT),
            &linked,
            signed.mutation(),
            None,
        )
        .await
        .unwrap();
        match (result.outcome, failure) {
            (ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))), None) => {
                assert_eq!(data["task_id"], TASK);
                assert_eq!(data["deliveries"][0]["recipient_session_id"], session);
            }
            (ReceiptOutcome::Terminal(Terminal::Failure { code, .. }), Some(expected)) => {
                assert_eq!(code, expected)
            }
            (other, _) => panic!("unexpected note receipt: {other:?}"),
        }
    }
}

async fn check_acknowledgment_invalidation(f: &Fixture, path: &[&str], delivery: &str) {
    let service = &f.identity.service;
    let owner = &f.identity.owner.access_token;
    let store = &f.identity.store;
    let freeze = ActivityAuthority::new(service.clone(), owner).unwrap();
    let stream_key = CursorKey::new(1, [27; 32]);
    let (frontier, ()) = store
        .activity_bootstrap(&freeze, &stream_key, async |_, _| Ok(()))
        .await
        .unwrap();
    let initial = f.owner(path, &[]).send().await.unwrap();
    let old_tag = initial.headers()["etag"].clone();

    check_exact_acknowledgment(f, delivery).await;
    for mode in [Start::Live(&frontier), Start::Resume(&frontier)] {
        let updates = store
            .activity_events(&freeze, &stream_key, mode)
            .await
            .unwrap();
        assert!(updates.body.contains(delivery));
        assert!(updates.body.contains("\"entity_kind\":\"delivery\""));
        assert!(!updates.body.contains("Synthetic owner note"));
    }
    let latest = fixture::data(
        f.owner(path, &[])
            .header("if-none-match", old_tag)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        latest["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["receipt"]["delivery_id"] == delivery && row["received"] == true)
    );
}

async fn check_worker_note(f: &Fixture, recipient: &Value) {
    let service = &f.identity.service;
    let session = f.session();
    f.status("active").await;
    let worker_note = json!({"body":"Synthetic worker note","recipient":recipient});
    let worker_note =
        decode_command_args("message_send", &serde_json::to_vec(&worker_note).unwrap()).unwrap();
    let sender = &f.agents[1];
    let worker_admission = service
        .mint(&sender.access_token, Audience::Agent)
        .await
        .unwrap();
    let worker_id = worker_admission.command_id.to_string();
    let worker_result = worker_write_composed(
        service,
        &sender.access_token,
        PROJECT,
        &worker_note,
        Mutation {
            command_id: &worker_id,
            admission: Some(worker_admission.proof()),
            signature: None,
        },
        None,
    )
    .await
    .unwrap();
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(worker_note))) =
        worker_result.outcome
    else {
        panic!("worker message refused");
    };
    assert_eq!(worker_note["origin"], "agent");
    assert_eq!(
        worker_note["deliveries"][0]["recipient_session_id"],
        session
    );
}

async fn check_pickup(f: &Fixture, path: &[&str]) {
    let session = f.session();
    sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation)
                 VALUES($1,'fixture-attempt',1,$2,$3,$3,'implementation','active',1)")
        .bind(PROJECT).bind(TASK).bind(session).execute(&f.identity.pool).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET active_attempt_id='fixture-attempt' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(TASK).execute(&f.identity.pool).await.unwrap();
    f.message(
        PROJECT,
        "general",
        (Some(TASK), "note"),
        "Saved for pickup",
        json!({}),
    )
    .await;
    let before = fixture::data(f.owner(path, &[]).send().await.unwrap()).await;
    assert!(
        before["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["message_id"] != "general")
    );
    let mut tx = f.identity.pool.begin().await.unwrap();
    checklist_store_communication::messages::pickup(&mut tx, PROJECT, Some(TASK), None, session)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let after = fixture::data(f.owner(path, &[]).send().await.unwrap()).await;
    assert!(
        after["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["message_id"] == "general"
                && r["receipt"]["recipient_session_id"] == session
                && r["received"] == false)
    );
}

async fn check_direction_and_stale_recipient(f: &Fixture, recipient: &Value, generation: &str) {
    let service = &f.identity.service;
    let owner = &f.identity.owner.access_token;
    let session = f.session();
    let direction =
        json!({"task_id":TASK,"body":"Protected owner direction","requires_action":true});
    let direction =
        decode_command_args("message_send", &serde_json::to_vec(&direction).unwrap()).unwrap();
    let signed = identity_fixture::sign_command(
        &f.identity,
        "message_send",
        Some(PROJECT),
        direction.normalized(),
    )
    .await;
    let outcome = owner_write_composed(
        service,
        owner,
        Some(PROJECT),
        &direction,
        signed.mutation(),
        None,
    )
    .await
    .unwrap()
    .outcome;
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(direction))) = outcome
    else {
        panic!("protected direction refused");
    };
    assert_eq!(direction["origin"], "human_ui");
    assert_eq!(direction["requires_action"], true);
    assert_eq!(direction["deliveries"][0]["recipient_session_id"], session);

    let stale = json!({"body":"Stale owner intent","recipient":recipient,"expected_recipient_generation":generation});
    let stale = decode_command_args("message_send", &serde_json::to_vec(&stale).unwrap()).unwrap();
    let signed = identity_fixture::sign_command(
        &f.identity,
        "message_send",
        Some(PROJECT),
        stale.normalized(),
    )
    .await;
    assert_eq!(f.reenroll().await.issuer_id, session);
    let result = owner_write_composed(
        service,
        owner,
        Some(PROJECT),
        &stale,
        signed.mutation(),
        None,
    )
    .await
    .unwrap();
    assert!(
        matches!(result.outcome,ReceiptOutcome::Terminal(Terminal::Failure { code, .. })
        if code == "RECIPIENT_CHANGED")
    );
}

pub(super) async fn one_row_continuations_seek_over_retained_history() {
    let f = Fixture::new().await;
    let pool = &f.identity.pool;
    sqlx::query(
        "INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state)
         SELECT 'retained-'||lpad(n::text,5,'0'),1,'claude',1,'ended' FROM generate_series(1,2000) n",
    ).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.session_projects(project_id,session_id,generation,status,inbox_ordinal)
         SELECT $1,id,1,'linked',0 FROM checklist.sessions WHERE id LIKE 'retained-%' ORDER BY id",
    ).bind(PROJECT).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at,details)
         SELECT $1,'receipt-'||lpad(n::text,5,'0'),1,$2,'system','system','system','note','all',
                'Retained note',statement_timestamp(),jsonb_build_object('delivery_omissions',
                jsonb_build_array(jsonb_build_object('recipient_session_id',$3::text,'state','not_delivered_binding_stale')))
         FROM generate_series(1,2000) n",
    ).bind(PROJECT).bind(TASK).bind(f.session()).execute(pool).await.unwrap();

    let read = |family: &'static str, cursor: Option<&str>| {
        let common = [("project_id", PROJECT), ("limit", "1")];
        let mut params = common.to_vec();
        if family == "roster" {
            params.push(("include_ended", "true"));
            params.push(("machine_id", "unknown"));
        }
        if let Some(cursor) = cursor {
            params.push(("cursor", cursor));
        }
        if family == "roster" {
            f.owner(&["v1", "agents"], &params)
        } else {
            f.owner(&["v1", "agents", f.session(), "received"], &params)
        }
    };
    for family in ["roster", "received"] {
        let first = fixture::data(read(family, None).send().await.unwrap()).await;
        let cursor = first["next_cursor"]
            .as_str()
            .expect("one row has a continuation");
        let second = fixture::data(read(family, Some(cursor)).send().await.unwrap()).await;
        assert_eq!(second["items"].as_array().unwrap().len(), 1);
        assert_ne!(first["items"], second["items"]);
    }

    check_history_query_plans(&f).await;
}

async fn check_history_query_plans(f: &Fixture) {
    let pool = &f.identity.pool;
    let roster: Value = sqlx::query_scalar(concat!(
        "EXPLAIN (ANALYZE, FORMAT JSON) ",
        include_str!("../../../checklist-store-agent-service/src/agents/roster.sql"),
    ))
    .bind([PROJECT].as_slice())
    .bind(PROJECT)
    .bind("unknown")
    .bind(true)
    .bind("retained-01000")
    .bind(2_i64)
    .fetch_one(pool)
    .await
    .unwrap();

    let sort_time: i64 = sqlx::query_scalar(
        "SELECT -(extract(epoch FROM created_at)*1000000)::bigint
         FROM checklist.messages WHERE project_id=$1 AND id='receipt-01000'",
    )
    .bind(PROJECT)
    .fetch_one(pool)
    .await
    .unwrap();
    let received: Value = sqlx::query_scalar(concat!(
        "EXPLAIN (ANALYZE, FORMAT JSON) ",
        include_str!("../../../checklist-store-agent-service/src/agents/received_page.sql"),
    ))
    .bind([PROJECT].as_slice())
    .bind(f.session())
    .bind(PROJECT)
    .bind(TASK)
    .bind(sort_time)
    .bind("r:receipt-01000:1")
    .bind(2_i64)
    .fetch_one(pool)
    .await
    .unwrap();

    assert!(seek(&roster[0]["Plan"], "agents_roster_all"), "{roster}");
    assert!(
        seek(&received[0]["Plan"], "agents_received_keyset"),
        "{received}"
    );
    assert_eq!(history_rows(&roster[0]["Plan"]), 2.0, "{roster}");
    assert!(history_rows(&received[0]["Plan"]) <= 6.0, "{received}");
}

fn seek(plan: &Value, index: &str) -> bool {
    if plan["Index Name"] == index {
        assert!(
            plan["Index Cond"]
                .as_str()
                .is_some_and(|condition| condition.contains(" > "))
        );
        assert_eq!(plan["Actual Rows"].as_f64(), Some(2.0), "{plan}");
        assert_eq!(plan["Actual Loops"].as_f64(), Some(1.0), "{plan}");
        assert!(
            plan.get("Rows Removed by Filter")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                <= 2.0,
            "{plan}"
        );
        return true;
    }
    plan["Plans"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|child| seek(child, index))
}
fn history_rows(plan: &Value) -> f64 {
    let rows = if matches!(
        plan["Relation Name"].as_str(),
        Some(
            "agents_received_rows"
                | "agents_roster_sessions"
                | "messages"
                | "deliveries"
                | "sessions"
        )
    ) {
        let number = |field| plan[field].as_f64().unwrap_or(0.0);
        (number("Actual Rows") + number("Rows Removed by Filter")) * number("Actual Loops")
    } else {
        0.0
    };
    rows + plan["Plans"]
        .as_array()
        .into_iter()
        .flatten()
        .map(history_rows)
        .sum::<f64>()
}

async fn check_exact_acknowledgment(f: &Fixture, delivery: &str) {
    let service = &f.identity.service;
    for (agent, exact) in [(&f.agents[1], false), (&f.agents[0], true)] {
        let admission = service
            .mint(&agent.access_token, Audience::Agent)
            .await
            .unwrap();
        let command_id = admission.command_id.to_string();
        let ack = decode_command_args(
            "message_ack",
            &serde_json::to_vec(&json!({"delivery_id":delivery})).unwrap(),
        )
        .unwrap();
        let receipt = worker_write_composed(
            service,
            &agent.access_token,
            PROJECT,
            &ack,
            Mutation {
                command_id: &command_id,
                admission: Some(admission.proof()),
                signature: None,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            matches!(
                receipt.outcome,
                ReceiptOutcome::Terminal(Terminal::Success(_))
            ),
            exact
        );
    }
}
