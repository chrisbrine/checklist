use super::*;

pub(super) async fn received_preserves_exact_copies_history_and_plain_text() {
    let f = Fixture::new().await;
    let body = seed_received_rows(&f).await;
    let session = f.session();
    let paths = ["v1", "agents", session, "received"];
    let (etag, routing_id) = check_received_rows(&f, &paths).await;
    check_plain_text(&f, &paths, &etag, &body).await;
    check_received_status_changes(&f, &paths, &etag, &routing_id).await;
    check_acknowledgment_and_revocation(&f, &paths, etag).await;
    check_body_bounds(&f, &paths, &body).await;
}

async fn seed_received_rows(f: &Fixture) -> String {
    let session = f.session();
    f.message(
        PROJECT,
        "current",
        (Some(TASK), "owner_direction"),
        "Protected fixture",
        serde_json::json!({}),
    )
    .await;
    f.delivery(PROJECT, "current", "copy-current", (session, 1), "queued")
        .await;
    f.delivery(PROJECT, "current", "copy-fenced", (session, 2), "fenced")
        .await;
    f.message(
        PROJECT,
        "sibling",
        (Some(TASK), "finding"),
        "Another recipient",
        serde_json::json!({}),
    )
    .await;
    f.delivery(
        PROJECT,
        "sibling",
        "sibling-copy",
        (&f.agents[1].issuer_id, 1),
        "acknowledged",
    )
    .await;
    f.message(
        PROJECT,
        "general",
        (Some(TASK), "note"),
        "General pickup",
        serde_json::json!({}),
    )
    .await;
    seed_received_bodies(f, session).await
}

async fn seed_received_bodies(f: &Fixture, session: &str) -> String {
    f.message(
        PROJECT,
        "route",
        (Some(TASK), "handoff"),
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
    f.message(
        PROJECT,
        "text",
        (None, "note"),
        &body,
        serde_json::json!({}),
    )
    .await;
    f.delivery(PROJECT, "text", "copy-text", (session, 1), "relayed")
        .await;
    f.message(
        OTHER_PROJECT,
        "current",
        (Some(TASK), "verdict"),
        "Other project same ticket",
        serde_json::json!({}),
    )
    .await;
    f.delivery(
        OTHER_PROJECT,
        "current",
        "copy-current",
        (session, 1),
        "acknowledged",
    )
    .await;
    body
}

async fn check_received_rows(
    f: &Fixture,
    paths: &[&str],
) -> (reqwest::header::HeaderValue, String) {
    let session = f.session();
    let response = f.owner(paths, &[]).send().await.unwrap();
    let etag = response.headers()["etag"].clone();
    let all = fixture::data(response).await;
    let items = all["items"].as_array().unwrap();
    check_received_summary(items);
    let route = items.iter().find(|r| r["kind"] == "handoff").unwrap();
    let routing_id = route["receipt"]["routing_id"].as_str().unwrap().to_owned();
    assert_eq!(route["receipt"]["recipient_session_id"], session);
    assert_eq!(route["receipt"]["recipient_generation"], "88");
    assert_eq!(route["received"], false);
    (etag, routing_id)
}

fn check_received_summary(items: &[Value]) {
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
}

async fn check_plain_text(
    f: &Fixture,
    paths: &[&str],
    etag: &reqwest::header::HeaderValue,
    body: &str,
) {
    let text_args = [("project_id", PROJECT), ("message_id", "text")];
    let text = f
        .owner(paths, &text_args)
        .header("if-none-match", etag.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(text.status(), StatusCode::OK);
    assert_eq!(text.headers()["content-type"], "text/plain; charset=utf-8");
    assert_eq!(text.headers()["cache-control"], "no-store");
    assert_eq!(text.bytes().await.unwrap().as_ref(), body.as_bytes());
    let routed_body = f
        .owner(paths, &[("project_id", PROJECT), ("message_id", "route")])
        .send()
        .await
        .unwrap();
    assert_eq!(routed_body.text().await.unwrap(), "Named routing evidence");
    for id in ["sibling", "general"] {
        let denied = f
            .owner(paths, &[("project_id", PROJECT), ("message_id", id)])
            .send()
            .await
            .unwrap();
        fixture::error(denied, StatusCode::NOT_FOUND, "NOT_FOUND").await;
    }
    let mixed = f
        .owner(
            paths,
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
}

async fn check_received_status_changes(
    f: &Fixture,
    paths: &[&str],
    etag: &reqwest::header::HeaderValue,
    routing_id: &str,
) {
    let first = fixture::data(f.owner(paths, &[("limit", "1")]).send().await.unwrap()).await;
    for state in ["done", "canceled", "active"] {
        f.status(state).await;
        let response = f
            .owner(paths, &[("project_id", PROJECT)])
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
                .owner(paths, &[("limit", "1"), ("cursor", cursor(&first))])
                .send()
                .await
                .unwrap();
            fixture::error(stale, StatusCode::CONFLICT, "CURSOR_RESET").await;
        }
    }
}

async fn check_acknowledgment_and_revocation(
    f: &Fixture,
    paths: &[&str],
    etag: reqwest::header::HeaderValue,
) {
    sqlx::query("UPDATE checklist.deliveries SET revision=revision+1,state='acknowledged',
                external_outcome='acknowledged',acknowledged_at=clock_timestamp() WHERE project_id=$1 AND id='copy-current'")
        .bind(PROJECT).execute(&f.identity.pool).await.unwrap();
    let latest = f
        .owner(paths, &[])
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
        f.owner(paths, &[])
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
            paths,
            &[("project_id", OTHER_PROJECT), ("message_id", "current")],
        )
        .send()
        .await
        .unwrap();
    fixture::error(revoked, StatusCode::FORBIDDEN, "FORBIDDEN").await;
    let scoped = fixture::data(f.owner(paths, &[]).send().await.unwrap()).await;
    assert!(
        scoped["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["project_id"] == PROJECT)
    );
}

async fn check_body_bounds(f: &Fixture, paths: &[&str], body: &str) {
    let session = f.session();
    let denied = checklist_store_runtime::agents::received_body::<()>(
        f.identity.service.clone(),
        &f.identity.owner.access_token,
        session,
        &checklist_store_agent_service::agents::ReceivedQuery {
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
        Err(checklist_store_projects::ReadError::Rule(
            "PROJECTION_BUSY",
            _
        ))
    ));

    f.message(
        PROJECT,
        "oversize",
        (None, "note"),
        &"a".repeat(8 * 1024 * 1024 + 1),
        serde_json::json!({}),
    )
    .await;
    f.delivery(PROJECT, "oversize", "copy-oversize", (session, 1), "queued")
        .await;
    let over = f
        .owner(
            paths,
            &[("project_id", PROJECT), ("message_id", "oversize")],
        )
        .send()
        .await
        .unwrap();
    fixture::error(over, StatusCode::PAYLOAD_TOO_LARGE, "FILE_TOO_LARGE").await;
}

pub(super) async fn byte_budget_and_bytewise_ids_use_stable_continuations() {
    let f = Fixture::new().await;
    seed_bytewise_rows(&f).await;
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

async fn seed_bytewise_rows(f: &Fixture) {
    for n in 0..32 {
        let msg = format!("byte-{n:02}");
        f.message(
            PROJECT,
            &msg,
            (None, "note"),
            &"\u{0001}".repeat(8300),
            serde_json::json!({}),
        )
        .await;
        f.delivery(PROJECT, &msg, &msg, (f.session(), 1), "queued")
            .await;
    }
    for id in ["café", "cafe\u{301}"] {
        f.message(PROJECT, id, (None, "note"), id, serde_json::json!({}))
            .await;
        f.delivery(PROJECT, id, id, (f.session(), 1), "queued")
            .await;
    }
}
