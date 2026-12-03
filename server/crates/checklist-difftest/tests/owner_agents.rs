//! Owner Agents surface against real authority and disposable PostgreSQL.

#[path = "owner_agents/fixture.rs"]
mod fixture;
#[expect(
    dead_code,
    reason = "the shared identity fixture covers additional routes"
)]
#[path = "identity/fixtures.rs"]
mod identity_fixture;

use fixture::{Fixture, OTHER_PROJECT, OWNER_ID, PROJECT, TASK};
use reqwest::StatusCode;
use serde_json::{Value, json};

#[tokio::test]
async fn invalid_retained_copies_cannot_create_a_roster_link() {
    let f = Fixture::new().await;
    for (recipient, invalid_message) in [("invalid-message", true), ("invalid-copy", false)] {
        sqlx::query(
            "INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state)
                     VALUES($1,1,'claude',1,'ended')",
        )
        .bind(recipient)
        .execute(&f.identity.pool)
        .await
        .unwrap();
        f.message(
            PROJECT,
            recipient,
            None,
            "note",
            "Synthetic retained row",
            json!({"canonical_record_invalid":invalid_message}),
        )
        .await;
        f.delivery(PROJECT, recipient, recipient, recipient, 1, "queued")
            .await;
        if !invalid_message {
            sqlx::query(
                "UPDATE checklist.deliveries SET details='{\"canonical_record_invalid\":true}'
                         WHERE project_id=$1 AND id=$2",
            )
            .bind(PROJECT)
            .bind(recipient)
            .execute(&f.identity.pool)
            .await
            .unwrap();
        }
        fixture::error(
            f.owner(
                &["v1", "agents", recipient, "received"],
                &[("project_id", PROJECT)],
            )
            .send()
            .await
            .unwrap(),
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
        )
        .await;
    }
    let machines = fixture::data(
        f.owner(&["v1", "agents"], &[("project_id", PROJECT)])
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        machines["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["machine_id"] != "unknown")
    );
    let unknown = fixture::data(
        f.owner(
            &["v1", "agents"],
            &[
                ("project_id", PROJECT),
                ("machine_id", "unknown"),
                ("include_ended", "true"),
            ],
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(unknown["items"], json!([]));
}

#[tokio::test]
async fn received_shows_native_status_on_the_same_copy_until_exact_acknowledgment() {
    use checklist_api::communication::{decode_command_args, owner_write, worker_write};
    use checklist_store::{
        admission::{ReceiptBody, ReceiptOutcome, Terminal},
        identity::Mutation,
    };

    let f = Fixture::new().await;
    let (machine, agent, target) = f.claude_desktop().await;
    let service = &f.identity.service;
    let access = &machine.access_token;
    let args = decode_command_args("message_send", &serde_json::to_vec(&json!({
        "task_id":TASK,"body":"Synthetic note for Claude", "kind":"note", "expects_reply":true,
        "recipient":{"kind":"session","session_id":target.session_id},"expected_recipient_generation":"1"
    })).unwrap()).unwrap();
    let signed = identity_fixture::sign_command(
        &f.identity,
        "message_send",
        Some(PROJECT),
        args.normalized(),
    )
    .await;
    let receipt = owner_write(
        service,
        &f.identity.owner.access_token,
        Some(PROJECT),
        &args,
        signed.mutation(),
    )
    .await
    .unwrap();
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(note))) = receipt.outcome
    else {
        panic!("expected the signed note to succeed");
    };
    let deserialize = |value: Value| serde_json::from_value(value).unwrap();
    let job = service
        .desktop_lease(access, &target, deserialize(json!({"action":"claim"})))
        .await
        .unwrap();
    let copy = &job["delivery_id"];
    assert_eq!(*copy, note["deliveries"][0]["id"]);
    let admitted = service
        .desktop_lease(
            access,
            &target,
            deserialize(json!({
                "action":"admit","delivery_id":copy,"lease":job["lease"]
            })),
        )
        .await
        .unwrap();
    let intent = &admitted["intent"];
    service
        .desktop_result(
            access,
            &target,
            copy.as_str().unwrap().parse().unwrap(),
            &serde_json::from_value(json!({
                "lease":job["lease"],"intent":intent,"result":{"kind":"transport_written"}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let received = async || {
        let page = fixture::data(
            f.owner(
                &["v1", "agents", &target.session_id, "received"],
                &[("project_id", PROJECT)],
            )
            .send()
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["receipt"]["delivery_id"], *copy);
        page["items"][0].clone()
    };
    assert_eq!(received().await["receipt"]["state"], "relayed");
    for status in ["held", "refused", "expired"] {
        service
            .desktop_observation(
                access,
                &target,
                serde_json::from_value(json!({
                    "kind":"claude_status","delivery_id":copy,"intent":intent,
                    "original_message_id":note["id"],"status":status
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let row = received().await;
        assert_eq!(row["receipt"]["state"], status);
        assert_eq!(row["receipt"]["transport_outcome"], "delivered");
        let stored_time: String = sqlx::query_scalar("SELECT to_jsonb(updated_at)#>>'{}' FROM checklist.deliveries WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(copy.as_str().unwrap()).fetch_one(&f.identity.pool).await.unwrap();
        assert_eq!(row["receipt"]["updated_at"], stored_time);
        assert_eq!(row["received"], false);
    }
    let args = decode_command_args(
        "message_ack",
        &serde_json::to_vec(&json!({"delivery_id":copy})).unwrap(),
    )
    .unwrap();
    let access = &agent.access_token;
    let admission = service
        .mint(access, checklist_domain::identity::Audience::Agent)
        .await
        .unwrap();
    let acknowledged = worker_write(
        service,
        access,
        PROJECT,
        &args,
        Mutation {
            command_id: &admission.command_id.to_string(),
            admission: Some(admission.proof()),
            signature: None,
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(
            acknowledged.outcome,
            ReceiptOutcome::Terminal(Terminal::Success(_))
        ),
        "exact acknowledgment receipt: {:?}",
        acknowledged.outcome
    );
    let row = received().await;
    assert_eq!(row["receipt"]["state"], "acknowledged");
    assert_eq!(row["received"], true);
}

#[tokio::test]
async fn roster_pages_only_covered_machine_and_session_links() {
    let f = Fixture::new().await;
    f.unlinked_machine().await;
    f.retained_session().await;
    sqlx::query(
        "INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state)
                 VALUES('routing-only',1,'claude',4,'fenced')",
    )
    .execute(&f.identity.pool)
    .await
    .unwrap();
    f.message(PROJECT, "route-only", None, "handoff", "Retained routing", serde_json::json!({
        "delivery_omissions":[{"recipient_session_id":"routing-only","state":"not_delivered_binding_stale"}]
    })).await;
    let first = f
        .owner(&["v1", "agents"], &[("limit", "1")])
        .send()
        .await
        .unwrap();
    assert!(first.headers().contains_key("etag"));
    let first = fixture::data(first).await;
    assert_eq!(first["items"][0]["machine_id"], "machine-fixture");
    assert_eq!(first["has_more"], true);
    let second = fixture::data(
        f.owner(
            &["v1", "agents"],
            &[("limit", "1"), ("cursor", cursor(&first))],
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(second["items"][0]["machine_id"], "unknown");
    assert!(second["items"][0]["last_verified_contact_at"].is_null());
    let third = fixture::data(
        f.owner(
            &["v1", "agents"],
            &[("limit", "1"), ("cursor", cursor(&second))],
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(third["items"][0]["machine_id"], "unlinked");
    assert!(third["items"][0]["last_verified_contact_at"].is_string());
    assert_eq!(third["has_more"], false);
    let other = fixture::data(
        f.owner(&["v1", "agents"], &[("project_id", OTHER_PROJECT)])
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(other["items"].as_array().unwrap().is_empty());
    let rejected = f
        .owner(
            &["v1", "agents"],
            &[
                ("project_id", PROJECT),
                ("limit", "1"),
                ("cursor", cursor(&first)),
            ],
        )
        .send()
        .await
        .unwrap();
    fixture::error(rejected, StatusCode::CONFLICT, "CURSOR_RESET").await;
    let unknown = [
        ("project_id", PROJECT),
        ("machine_id", "unknown"),
        ("include_ended", "true"),
    ];
    let retained = fixture::data(f.owner(&["v1", "agents"], &unknown).send().await.unwrap()).await;
    assert_eq!(retained["items"][0]["session_id"], "retained");
    assert!(retained["items"][0]["machine_id"].is_null());
    assert_eq!(retained["items"][0]["observation_state"], "unknown");
    assert_eq!(retained["items"][1]["session_id"], "routing-only");
    let receipts = fixture::data(
        f.owner(
            &["v1", "agents", "routing-only", "received"],
            &[("project_id", PROJECT)],
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(receipts["items"][0]["message_id"], "route-only");
    assert!(receipts["items"][0]["receipt"]["recipient_generation"].is_null());
    assert!(
        fixture::data(
            f.owner(&["v1", "agents"], &unknown[..2])
                .send()
                .await
                .unwrap()
        )
        .await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    sqlx::query("UPDATE checklist.sessions SET last_seen='2001-01-01T00:00:00Z' WHERE id=$1")
        .bind(f.session())
        .execute(&f.identity.pool)
        .await
        .unwrap();
    let sessions = fixture::data(
        f.owner(
            &["v1", "agents"],
            &[("machine_id", "machine-fixture"), ("project_id", PROJECT)],
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    let quiet = sessions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["session_id"] == f.session())
        .unwrap();
    assert_eq!(quiet["state"], "current");
    assert_eq!(quiet["observation_state"], "observed");
    assert!(
        quiet["last_observed_at"]
            .as_str()
            .unwrap()
            .starts_with("2001-01-01")
    );

    for token in [&f.machine.access_token, &f.agents[0].access_token] {
        for path in [
            &["v1", "agents"][..],
            &["v1", "agents", f.session(), "received"],
        ] {
            let response = f.get(token, path, &[]).send().await.unwrap();
            fixture::error(response, StatusCode::FORBIDDEN, "FORBIDDEN").await;
        }
    }
    let wrong_limit = f
        .owner(&["v1", "agents"], &[("limit", "51")])
        .send()
        .await
        .unwrap();
    fixture::error(wrong_limit, StatusCode::BAD_REQUEST, "INVALID_INPUT").await;
}

#[tokio::test]
async fn received_preserves_exact_copies_history_and_plain_text() {
    let f = Fixture::new().await;
    let session = f.session();
    f.message(
        PROJECT,
        "current",
        Some(TASK),
        "owner_direction",
        "Protected fixture",
        serde_json::json!({}),
    )
    .await;
    f.delivery(PROJECT, "current", "copy-current", session, 1, "queued")
        .await;
    f.delivery(PROJECT, "current", "copy-fenced", session, 2, "fenced")
        .await;
    f.message(
        PROJECT,
        "sibling",
        Some(TASK),
        "finding",
        "Another recipient",
        serde_json::json!({}),
    )
    .await;
    f.delivery(
        PROJECT,
        "sibling",
        "sibling-copy",
        &f.agents[1].issuer_id,
        1,
        "acknowledged",
    )
    .await;
    f.message(
        PROJECT,
        "general",
        Some(TASK),
        "note",
        "General pickup",
        serde_json::json!({}),
    )
    .await;
    f.message(
        PROJECT,
        "route",
        Some(TASK),
        "handoff",
        "Named routing evidence",
        serde_json::json!({"delivery_omissions":[
            {"project_id":PROJECT,"message_id":"route","recipient_session_id":session,
             "state":"not_delivered_binding_stale","binding_authorization_generation":"88"},
            {"project_id":OTHER_PROJECT,"message_id":"route","recipient_session_id":session,
             "state":"not_delivered_binding_stale"}
        ]}),
    )
    .await;
    let body = "É\t<literal>\n🚚".repeat(30_000);
    f.message(PROJECT, "text", None, "note", &body, serde_json::json!({}))
        .await;
    f.delivery(PROJECT, "text", "copy-text", session, 1, "relayed")
        .await;
    f.message(
        OTHER_PROJECT,
        "current",
        Some(TASK),
        "verdict",
        "Other project same ticket",
        serde_json::json!({}),
    )
    .await;
    f.delivery(
        OTHER_PROJECT,
        "current",
        "copy-current",
        session,
        1,
        "acknowledged",
    )
    .await;

    let paths = ["v1", "agents", session, "received"];
    let response = f.owner(&paths, &[]).send().await.unwrap();
    let etag = response.headers()["etag"].clone();
    let all = fixture::data(response).await;
    let items = all["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    assert_eq!(items[0]["project_id"], OTHER_PROJECT);
    assert_eq!(items[0]["task_id"], TASK);
    assert_eq!(items[0]["receipt"]["delivery_id"], "copy-current");
    assert_eq!(items[0]["received"], true);
    assert_eq!(items[1]["message_id"], "text");
    assert!(items[1]["task_id"].is_null());
    assert_eq!(items[1]["receipt"]["state"], "relayed");
    assert_eq!(items[1]["received"], false);
    assert!(items[1]["text_preview"].as_str().unwrap().len() <= 8192);
    assert_eq!(items[1]["truncated"], true);
    assert!(items.iter().any(|row| row["receipt"]["state"] == "fenced"));
    let route = items.iter().find(|r| r["kind"] == "handoff").unwrap();
    let routing_id = route["receipt"]["routing_id"].as_str().unwrap().to_owned();
    assert_eq!(route["receipt"]["recipient_session_id"], session);
    assert_eq!(route["receipt"]["recipient_generation"], "88");
    assert_eq!(route["received"], false);

    let text_args = [("project_id", PROJECT), ("message_id", "text")];
    let text = f
        .owner(&paths, &text_args)
        .header("if-none-match", etag.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(text.status(), StatusCode::OK);
    assert_eq!(text.headers()["content-type"], "text/plain; charset=utf-8");
    assert_eq!(text.headers()["cache-control"], "no-store");
    assert_eq!(text.bytes().await.unwrap().as_ref(), body.as_bytes());
    let routed_body = f
        .owner(&paths, &[("project_id", PROJECT), ("message_id", "route")])
        .send()
        .await
        .unwrap();
    assert_eq!(routed_body.text().await.unwrap(), "Named routing evidence");
    for id in ["sibling", "general"] {
        let denied = f
            .owner(&paths, &[("project_id", PROJECT), ("message_id", id)])
            .send()
            .await
            .unwrap();
        fixture::error(denied, StatusCode::NOT_FOUND, "NOT_FOUND").await;
    }
    let mixed = f
        .owner(
            &paths,
            &[
                ("project_id", PROJECT),
                ("message_id", "text"),
                ("limit", "1"),
            ],
        )
        .send()
        .await
        .unwrap();
    fixture::error(mixed, StatusCode::BAD_REQUEST, "INVALID_INPUT").await;

    let first = fixture::data(f.owner(&paths, &[("limit", "1")]).send().await.unwrap()).await;
    for state in ["done", "canceled", "active"] {
        f.status(state).await;
        let response = f
            .owner(&paths, &[("project_id", PROJECT)])
            .header("if-none-match", etag.clone())
            .send()
            .await
            .unwrap();
        let scoped = fixture::data(response).await;
        assert_eq!(scoped["send_target"]["recipient_generation"], "1");
        let items = scoped["items"].as_array().unwrap();
        for ticket in items.iter().filter(|r| r["task_id"] == TASK) {
            assert_eq!(ticket["ticket_status_category"], state);
            assert_eq!(ticket["task_key"], "ID-1");
        }
        assert!(
            items
                .iter()
                .any(|r| r["receipt"]["routing_id"] == routing_id)
        );
        if state == "done" {
            let stale = f
                .owner(&paths, &[("limit", "1"), ("cursor", cursor(&first))])
                .send()
                .await
                .unwrap();
            fixture::error(stale, StatusCode::CONFLICT, "CURSOR_RESET").await;
        }
    }
    sqlx::query("UPDATE checklist.deliveries SET revision=revision+1,state='acknowledged',
                external_outcome='acknowledged',acknowledged_at=clock_timestamp() WHERE project_id=$1 AND id='copy-current'")
        .bind(PROJECT).execute(&f.identity.pool).await.unwrap();
    let latest = f
        .owner(&paths, &[])
        .header("if-none-match", etag)
        .send()
        .await
        .unwrap();
    let new_tag = latest.headers()["etag"].clone();
    let latest = fixture::data(latest).await;
    assert!(
        latest["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| (r["project_id"] == PROJECT)
                && (r["receipt"]["delivery_id"] == "copy-current")
                && r["received"] == true)
    );
    assert_eq!(
        f.owner(&paths, &[])
            .header("if-none-match", new_tag)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_MODIFIED
    );
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(OTHER_PROJECT).bind(OWNER_ID).execute(&f.identity.pool).await.unwrap();
    let revoked = f
        .owner(
            &paths,
            &[("project_id", OTHER_PROJECT), ("message_id", "current")],
        )
        .send()
        .await
        .unwrap();
    fixture::error(revoked, StatusCode::FORBIDDEN, "FORBIDDEN").await;
    let scoped = fixture::data(f.owner(&paths, &[]).send().await.unwrap()).await;
    assert!(
        scoped["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["project_id"] == PROJECT)
    );

    let denied = checklist_store::agents::received_body::<()>(
        f.identity.service.clone(),
        &f.identity.owner.access_token,
        session,
        &checklist_store::agents::ReceivedQuery {
            project_id: Some(PROJECT.into()),
            message_id: Some("text".into()),
            limit: None,
            cursor: None,
        },
        |expected_bytes| {
            assert_eq!(expected_bytes, body.len());
            None
        },
    )
    .await;
    assert!(matches!(
        denied,
        Err(checklist_store::projects::ReadError::Rule(
            "PROJECTION_BUSY",
            _
        ))
    ));

    f.message(
        PROJECT,
        "oversize",
        None,
        "note",
        &"a".repeat(8 * 1024 * 1024 + 1),
        serde_json::json!({}),
    )
    .await;
    f.delivery(PROJECT, "oversize", "copy-oversize", session, 1, "queued")
        .await;
    let over = f
        .owner(
            &paths,
            &[("project_id", PROJECT), ("message_id", "oversize")],
        )
        .send()
        .await
        .unwrap();
    fixture::error(over, StatusCode::PAYLOAD_TOO_LARGE, "FILE_TOO_LARGE").await;
}

#[tokio::test]
async fn byte_budget_and_bytewise_ids_use_stable_continuations() {
    let f = Fixture::new().await;
    for n in 0..32 {
        let msg = format!("byte-{n:02}");
        f.message(
            PROJECT,
            &msg,
            None,
            "note",
            &"\u{0001}".repeat(8300),
            serde_json::json!({}),
        )
        .await;
        f.delivery(PROJECT, &msg, &msg, f.session(), 1, "queued")
            .await;
    }
    for id in ["café", "cafe\u{301}"] {
        f.message(PROJECT, id, None, "note", id, serde_json::json!({}))
            .await;
        f.delivery(PROJECT, id, id, f.session(), 1, "queued").await;
    }
    let paths = ["v1", "agents", f.session(), "received"];
    let mut cursor = None::<String>;
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..12 {
        let mut query = vec![("project_id", PROJECT)];
        if let Some(cursor) = &cursor {
            query.push(("cursor", cursor));
        }
        let res = f.owner(&paths, &query).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.bytes().await.unwrap();
        assert!(bytes.len() <= 256 * 1024);
        let out: Value = serde_json::from_slice(&bytes).unwrap();
        let items = out["data"]["items"].as_array().unwrap();
        assert!(!items.is_empty() && items.len() <= 25);
        for item in items {
            assert!(seen.insert(item["message_id"].as_str().unwrap().to_owned()));
        }
        cursor = out["data"]["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 34);
    assert!(seen.contains("café") && seen.contains("cafe\u{301}"));
}

fn cursor(value: &Value) -> &str {
    value["next_cursor"].as_str().unwrap()
}

#[tokio::test]
async fn signed_notes_recover_one_receipt_and_exact_ack_invalidates_on_live_and_replay() {
    use checklist_api::communication::{decode_command_args, owner_write, worker_write};
    use checklist_domain::identity::Audience;
    use checklist_store::{
        activity::{CursorKey, Start},
        admission::{ReceiptBody, ReceiptOutcome, Terminal},
        identity::{ActivityAuthority, Mutation},
    };
    use serde_json::json;

    let f = Fixture::new().await;
    let service = &f.identity.service;
    let store = &f.identity.store;
    let owner = &f.identity.owner.access_token;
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
    assert_eq!(
        owner_write(service, owner, Some(PROJECT), &bad_args, proof.mutation())
            .await
            .unwrap_err()
            .code(),
        "OWNER_PROOF_REFUSED"
    );
    let sent = owner_write(
        service,
        owner,
        Some(PROJECT),
        &signed_args,
        proof.mutation(),
    )
    .await
    .unwrap();
    let recovered = service
        .owner_receipt(owner, Some(PROJECT), proof.mutation().command_id)
        .await
        .unwrap();
    let retry = owner_write(
        service,
        owner,
        Some(PROJECT),
        &signed_args,
        proof.mutation(),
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
    let delivery = sent["deliveries"][0]["id"].as_str().unwrap();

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
        let result = owner_write(service, owner, Some(PROJECT), &linked, signed.mutation())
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
    let freeze = ActivityAuthority::new(service.clone(), owner).unwrap();
    let stream_key = CursorKey::new(1, [27; 32]);
    let (frontier, ()) = store
        .activity_bootstrap(&freeze, &stream_key, async |_, _| Ok(()))
        .await
        .unwrap();
    let initial = f.owner(&path, &[]).send().await.unwrap();
    let old_tag = initial.headers()["etag"].clone();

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
        let receipt = worker_write(
            service,
            &agent.access_token,
            PROJECT,
            &ack,
            Mutation {
                command_id: &command_id,
                admission: Some(admission.proof()),
                signature: None,
            },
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
        f.owner(&path, &[])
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
    let worker_result = worker_write(
        service,
        &sender.access_token,
        PROJECT,
        &worker_note,
        Mutation {
            command_id: &worker_id,
            admission: Some(worker_admission.proof()),
            signature: None,
        },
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

    sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation)
                 VALUES($1,'fixture-attempt',1,$2,$3,$3,'implementation','active',1)")
        .bind(PROJECT).bind(TASK).bind(session).execute(&f.identity.pool).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET active_attempt_id='fixture-attempt' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(TASK).execute(&f.identity.pool).await.unwrap();
    f.message(
        PROJECT,
        "general",
        Some(TASK),
        "note",
        "Saved for pickup",
        json!({}),
    )
    .await;
    let before = fixture::data(f.owner(&path, &[]).send().await.unwrap()).await;
    assert!(
        before["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["message_id"] != "general")
    );
    let mut tx = f.identity.pool.begin().await.unwrap();
    checklist_store::communication::pickup(&mut tx, PROJECT, Some(TASK), None, session)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let after = fixture::data(f.owner(&path, &[]).send().await.unwrap()).await;
    assert!(
        after["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["message_id"] == "general"
                && r["receipt"]["recipient_session_id"] == session
                && r["received"] == false)
    );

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
    let outcome = owner_write(service, owner, Some(PROJECT), &direction, signed.mutation())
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
    let result = owner_write(service, owner, Some(PROJECT), &stale, signed.mutation())
        .await
        .unwrap();
    assert!(
        matches!(result.outcome,ReceiptOutcome::Terminal(Terminal::Failure { code, .. })
        if code == "RECIPIENT_CHANGED")
    );
}

#[tokio::test]
async fn one_row_continuations_seek_over_retained_history() {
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

    let roster: Value = sqlx::query_scalar(concat!(
        "EXPLAIN (ANALYZE, FORMAT JSON) ",
        include_str!("../../checklist-store/src/agents/roster.sql"),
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
        include_str!("../../checklist-store/src/agents/received_page.sql"),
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
    assert!(seek(&roster[0]["Plan"], "agents_roster_all"), "{roster}");
    assert!(
        seek(&received[0]["Plan"], "agents_received_keyset"),
        "{received}"
    );
    assert_eq!(history_rows(&roster[0]["Plan"]), 2.0, "{roster}");
    assert!(history_rows(&received[0]["Plan"]) <= 6.0, "{received}");
}
