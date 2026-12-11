use super::*;

pub(super) async fn unchanged_page(target: &Target<'_>, path: &str) -> String {
    let first = target.get(path).send().await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let tag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
    let first: serde_json::Value = serde_json::from_str(&first.text().await.unwrap()).unwrap();
    assert_eq!(first["data"]["tickets_page"]["has_more"], true);
    let repeated = target
        .get(path)
        .header(header::IF_NONE_MATCH, &tag)
        .send()
        .await
        .unwrap();
    assert_eq!(repeated.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(repeated.headers()[header::ETAG], tag);
    assert_eq!(repeated.headers()[header::CACHE_CONTROL], "no-store");
    assert!(repeated.bytes().await.unwrap().is_empty());
    for ignored in ["*".to_owned(), format!("W/{tag}")] {
        assert_eq!(
            target
                .get(path)
                .header(header::IF_NONE_MATCH, ignored)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    tag
}

pub(super) async fn check(f: &Fixture, target: &Target<'_>) {
    let first = body(target.get("/v1/tickets?limit=1")).await;
    let cursor = first["data"]["tickets_page"]["next_cursor"]
        .as_str()
        .unwrap();
    let bad = target
        .get(&format!("/v1/tickets?limit=2&cursor={cursor}"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::CONFLICT);
    let body: serde_json::Value = serde_json::from_str(&bad.text().await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "CURSOR_RESET");
    assert_received_cap(f, target).await;
    assert_json_cap(f, target).await;
}

async fn assert_received_cap(f: &Fixture, target: &Target<'_>) {
    sqlx::query(
        "UPDATE checklist.messages SET body=repeat('a',4194305)
       WHERE project_id='project-identity' AND id='private'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let reply = target
        .get("/v1/agents/agent/received?project_id={p}&message_id=private")
        .send()
        .await
        .unwrap();
    assert_large(reply).await;
}

async fn assert_json_cap(f: &Fixture, target: &Target<'_>) {
    sqlx::query(
        "UPDATE checklist.tickets SET title=repeat('a',4194305)
       WHERE project_id='project-identity' AND id='ticket-two'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let reply = target
        .get("/v1/projects/{p}/tickets/ticket-two")
        .send()
        .await
        .unwrap();
    assert_large(reply).await;
    let reply = target.get("/v1/tickets").send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let bytes = reply.bytes().await.unwrap();
    assert!(bytes.len() <= 4 * 1024 * 1024);
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["data"]["tickets_page"]["has_more"], true);
    let cursor = body["data"]["tickets_page"]["next_cursor"]
        .as_str()
        .unwrap();
    let reply = target
        .get(&format!("/v1/tickets?cursor={cursor}"))
        .send()
        .await
        .unwrap();
    assert_large(reply).await;
}

async fn assert_large(reply: reqwest::Response) {
    assert_eq!(reply.status(), StatusCode::PAYLOAD_TOO_LARGE, "{reply:?}");
    let value: serde_json::Value = serde_json::from_str(&reply.text().await.unwrap()).unwrap();
    assert_eq!(value["error"]["code"], "RESULT_TOO_LARGE");
}
