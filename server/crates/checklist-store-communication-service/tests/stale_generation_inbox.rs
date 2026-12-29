//! CL-1024 real PostgreSQL 19 regression tests: stale-generation `session_inbox`
//! and `pending_notes` resume guidance, non-resumable suppression, and strict
//! authorization-generation fencing on `message_ack`.

#[path = "stale_generation_inbox/helpers.rs"]
mod helpers;

use helpers::{Fixture, ORCH, PROJECT, TICKET_ACTIVE, TICKET_DONE, TRIAGE, WORKER};
use serde_json::{Value, json};
use sqlx::PgPool;

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn orchestrator_gen2_to_gen3_guides_to_resume_then_carries_and_acks_cleanly(db: PgPool) {
    let f = Fixture::new(db).await;
    let mut gen2_ids = Vec::new();
    for idx in 1..=6 {
        let sent = f
            .send_ticket_note(TICKET_DONE, &format!("HEIR-1297 update #{idx}"))
            .await;
        let del = &sent["deliveries"][0];
        assert_eq!(del["recipient_authorization_generation"], "2");
        assert_eq!(del["recipient_role"], "triage_orchestrator");
        gen2_ids.push(del["id"].as_str().unwrap().to_owned());
    }

    f.advance_orch_to_gen3().await;
    assert_eq!(f.run_carry(ORCH, 3).await, (None, 0));

    assert_pre_resume_actionable(&f).await;
    assert_pre_resume_pending(&f).await;
    assert_pre_resume_history_views(&f, &gen2_ids).await;
    assert_stale_gen2_ack_refused_with_zero_writes(&f, &gen2_ids[0]).await;

    f.resume_orchestration_and_pickup().await;
    let new_ids = assert_post_resume_deliveries(&f, &gen2_ids).await;
    ack_all_gen3_and_verify_cleared(&f, &new_ids, &gen2_ids[0]).await;
}

async fn assert_pre_resume_actionable(f: &Fixture) {
    let actionable = f
        .inbox_view(
            ORCH,
            3,
            json!({"view": "actionable", "task_id": TICKET_DONE}),
        )
        .await;
    assert_eq!(actionable["items"], json!([]), "{actionable}");
    assert_eq!(actionable["pending_counts"]["unread_deliveries"], 0);
    assert_eq!(actionable["pending_counts"]["unread_messages"], 0);
    assert_eq!(actionable["pending_counts"]["actionable_messages"], 0);
    assert_eq!(
        actionable["pending_counts"]["stale_generation_pending_resume"],
        6
    );
    assert_eq!(actionable["resume_required"], true);
    let next = actionable["next_actions"].as_array().unwrap();
    assert!(!next.iter().any(|a| a["tool"] == "message_ack"), "{next:?}");
    assert!(
        next.iter()
            .any(|a| a["tool"] == "work_resume" && a["arguments"]["triage_id"] == TRIAGE)
    );
    assert!(next.iter().any(|a| {
        a["tool"] == "triage_orchestrate"
            && a["arguments"]["action"] == "resume"
            && a["arguments"]["triage_id"] == TRIAGE
    }));
    assert_eq!(
        actionable["native_recovery"][0]["recovery_required_orchestrations"][0]["triage_id"],
        TRIAGE
    );
}

async fn assert_pre_resume_pending(f: &Fixture) {
    let pending = f
        .pending(ORCH, 3)
        .await
        .expect("resume guidance in pending_notes");
    assert_eq!(pending["observation_state"], "resume_required", "{pending}");
    assert_eq!(pending["items"], json!([]));
    assert_eq!(pending["resume_required"], true);
    assert_eq!(pending["stale_generation_pending_resume"], 6);
    assert!(
        pending["next_actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["tool"] == "triage_orchestrate" && a["arguments"]["action"] == "resume")
    );
}

async fn assert_pre_resume_history_views(f: &Fixture, gen2_ids: &[String]) {
    for view in ["history", "all"] {
        let hist = f
            .inbox_view(ORCH, 3, json!({"view": view, "task_id": TICKET_DONE}))
            .await;
        let items = hist["items"].as_array().unwrap();
        assert_eq!(items.len(), 6, "view={view}: {hist}");
        for item in items {
            assert_eq!(item["next_actions"], json!([]));
            assert_eq!(item["action_reasons"], json!([]));
            let del = &item["deliveries"][0];
            assert_eq!(del["recipient_authorization_generation"], "2");
            assert!(gen2_ids.iter().any(|id| id == del["id"].as_str().unwrap()));
            assert!(del.get("notification_ref").is_none());
        }
        assert_eq!(hist["pending_counts"]["unread_deliveries"], 0);
        assert_eq!(hist["pending_counts"]["actionable_messages"], 0);
    }
}

async fn assert_stale_gen2_ack_refused_with_zero_writes(f: &Fixture, stale_id: &str) {
    let (code, details) = f
        .run_command(ORCH, "message_ack", json!({"delivery_id": stale_id}))
        .await
        .unwrap_err();
    assert_eq!(code, "FORBIDDEN");
    assert_eq!(details["reason"], "stale_authorization_generation");
    assert_eq!(details["delivery_authorization_generation"], "2");
    assert_eq!(details["caller_authorization_generation"], "3");
    assert_eq!(details["next_action"]["tool"], "session_inbox");
    assert_eq!(f.delivery_state(stale_id).await, ("queued".into(), 1, None));
}

async fn assert_post_resume_deliveries(f: &Fixture, gen2_ids: &[String]) -> Vec<String> {
    let actionable = f
        .inbox_view(
            ORCH,
            3,
            json!({"view": "actionable", "task_id": TICKET_DONE}),
        )
        .await;
    let items = actionable["items"].as_array().unwrap();
    assert_eq!(items.len(), 6, "{actionable}");
    assert_eq!(actionable["next_actions"], json!([]));
    assert!(actionable.get("resume_required").is_none());
    assert_eq!(actionable["pending_counts"]["unread_deliveries"], 6);
    assert_eq!(actionable["pending_counts"]["actionable_messages"], 6);

    let pending = f
        .pending(ORCH, 3)
        .await
        .expect("gen-3 unread pending notes");
    assert_eq!(pending["observation_state"], "unread");
    assert!(pending.get("resume_required").is_none());

    items
        .iter()
        .map(|item| {
            let del = &item["deliveries"][0];
            let new_id = del["id"].as_str().unwrap().to_owned();
            assert_eq!(del["recipient_authorization_generation"], "3");
            assert!(!gen2_ids.iter().any(|old| old == &new_id));
            assert_eq!(item["next_actions"][0]["tool"], "message_ack");
            assert_eq!(item["next_actions"][0]["arguments"]["delivery_id"], new_id);
            new_id
        })
        .collect()
}

async fn ack_all_gen3_and_verify_cleared(f: &Fixture, new_ids: &[String], first_gen2: &str) {
    for new_id in new_ids {
        let acked = f
            .run_command(ORCH, "message_ack", json!({"delivery_id": new_id}))
            .await
            .unwrap();
        assert_eq!(acked["state"], "acknowledged");
    }

    let cleared = f
        .inbox_view(
            ORCH,
            3,
            json!({"view": "actionable", "task_id": TICKET_DONE}),
        )
        .await;
    assert_eq!(cleared["items"], json!([]));
    assert_eq!(cleared["pending_counts"]["unread_deliveries"], 0);
    assert_eq!(cleared["pending_counts"]["actionable_messages"], 0);
    assert!(f.pending(ORCH, 3).await.is_none());

    let (old_state, _, carried_to) = f.delivery_state(first_gen2).await;
    assert_eq!(old_state, "fenced");
    let carried_id = carried_to.expect("carried_to_delivery_id recorded");
    let (code, details) = f
        .run_command(ORCH, "message_ack", json!({"delivery_id": first_gen2}))
        .await
        .unwrap_err();
    assert_eq!(code, "FORBIDDEN");
    assert_eq!(details["carried_to_delivery_id"], carried_id);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn non_resumable_stale_deliveries_never_poison_actionable_or_pending_notes(db: PgPool) {
    let f = Fixture::new(db).await;
    let sent = f.send_ticket_note(TICKET_DONE, "Before grant change").await;
    let stale_id = sent["deliveries"][0]["id"].as_str().unwrap().to_owned();
    sqlx::query("UPDATE checklist.triage_orchestrations SET state = 'finished', ended_at = clock_timestamp() WHERE project_id = $1")
        .bind(PROJECT)
        .execute(&f.db)
        .await
        .unwrap();
    f.advance_orch_to_gen3().await;
    sqlx::query(
        "UPDATE checklist.project_grants SET generation = 5 WHERE project_id = $1 AND issuer_id = $2",
    )
    .bind(PROJECT)
    .bind(ORCH)
    .execute(&f.db)
    .await
    .unwrap();
    assert_eq!(f.run_carry(ORCH, 3).await, (None, 0));

    let actionable = f
        .inbox_view(
            ORCH,
            3,
            json!({"view": "actionable", "task_id": TICKET_DONE}),
        )
        .await;
    assert_eq!(actionable["items"], json!([]));
    assert_eq!(actionable["next_actions"], json!([]));
    assert!(actionable.get("resume_required").is_none());
    assert_eq!(actionable["pending_counts"]["unread_deliveries"], 0);
    assert_eq!(actionable["pending_counts"]["actionable_messages"], 0);
    assert!(
        actionable["pending_counts"]
            .get("stale_generation_pending_resume")
            .is_none()
    );
    assert!(f.pending(ORCH, 3).await.is_none());

    let all = f
        .inbox_view(ORCH, 3, json!({"view": "all", "task_id": TICKET_DONE}))
        .await;
    assert_eq!(all["items"].as_array().unwrap().len(), 1);
    assert_eq!(all["items"][0]["next_actions"], json!([]));
    assert_eq!(all["items"][0]["deliveries"][0]["id"], stale_id);
    assert_eq!(
        all["items"][0]["deliveries"][0]["recipient_authorization_generation"],
        "2"
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn stale_active_attempt_guides_to_work_resume_then_carries_after_recovery(db: PgPool) {
    let f = Fixture::new(db).await;
    f.seed_stale_attempt().await;

    let sent = f.send_ticket_note(TICKET_ACTIVE, "Holder update").await;
    let old_id = sent["deliveries"][0]["id"].as_str().unwrap().to_owned();
    f.advance_orch_to_gen3().await;
    assert_eq!(f.run_carry(ORCH, 3).await, (None, 0));

    let actionable = f
        .inbox_view(
            ORCH,
            3,
            json!({"view": "actionable", "task_id": TICKET_ACTIVE}),
        )
        .await;
    assert_eq!(actionable["items"], json!([]));
    assert_eq!(
        actionable["pending_counts"]["stale_generation_pending_resume"],
        1
    );
    assert!(
        actionable["next_actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| {
                a["tool"] == "work_resume"
                    && a["arguments"]["task_id"] == TICKET_ACTIVE
                    && a["arguments"]["attempt_id"] == "attempt-gen2"
            })
    );
    let pending = f.pending(ORCH, 3).await.expect("attempt resume guidance");
    assert_eq!(pending["observation_state"], "resume_required");
    assert_eq!(pending["items"], json!([]));

    f.recover_attempt_and_pickup().await;

    let after = f
        .inbox_view(
            ORCH,
            3,
            json!({"view": "actionable", "task_id": TICKET_ACTIVE}),
        )
        .await;
    assert_eq!(after["items"].as_array().unwrap().len(), 1);
    let new_id = after["items"][0]["deliveries"][0]["id"].as_str().unwrap();
    assert_ne!(new_id, old_id);
    assert_eq!(
        after["items"][0]["deliveries"][0]["recipient_authorization_generation"],
        "3"
    );
    let acked = f
        .run_command(ORCH, "message_ack", json!({"delivery_id": new_id}))
        .await
        .unwrap();
    assert_eq!(acked["state"], "acknowledged");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn message_ack_fences_wrong_session_and_revoked_grant_with_zero_writes(db: PgPool) {
    let f = Fixture::new(db).await;
    let sent = f.send_ticket_note(TICKET_DONE, "Fenced delivery").await;
    let del_id = sent["deliveries"][0]["id"].as_str().unwrap().to_owned();

    let wrong = f
        .run_command(WORKER, "message_ack", json!({"delivery_id": del_id}))
        .await
        .unwrap_err();
    assert_eq!(
        wrong,
        ("FORBIDDEN".into(), Value::Object(Default::default()))
    );
    assert_eq!(f.delivery_state(&del_id).await, ("queued".into(), 1, None));

    sqlx::query("UPDATE checklist.project_grants SET revoked_at = clock_timestamp() WHERE project_id = $1 AND issuer_id = $2")
        .bind(PROJECT)
        .bind(ORCH)
        .execute(&f.db)
        .await
        .unwrap();
    let revoked = f
        .run_command(ORCH, "message_ack", json!({"delivery_id": del_id}))
        .await
        .unwrap_err();
    assert_eq!(revoked.0, "FORBIDDEN");
    assert_eq!(f.delivery_state(&del_id).await, ("queued".into(), 1, None));
}
