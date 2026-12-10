use super::*;
use crate::registry::BOUNDED_RAW_BYTES;

pub(super) async fn run() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let sender = fixture.agent(WORKER, "worker", &["message_send"]).await;
    let token = fixture.agent(REVIEWER, "worker", &["session_inbox"]).await;
    let first = seed_notes(&fixture, &sender).await;
    let mcp = fixture
        .call(
            &token,
            "session_inbox",
            json!({"project_id":PROJECT}),
            JSON,
            "",
        )
        .await;
    assert_eq!(mcp["error"]["code"], "RESULT_TOO_LARGE");
    let route =
        format!("GET /v1/projects/{PROJECT}/inbox HTTP/1.1\r\nAuthorization: Bearer {token}");
    let (status, body) = fixture.request(&route, "").await;
    assert_eq!(status, 413);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "RESULT_TOO_LARGE"
    );
    check_carried(&fixture, &route, first["data"]["id"].as_str().unwrap()).await;
}

async fn check_carried(fixture: &Fixture, route: &str, first_id: &str) {
    sqlx::query(
        "UPDATE checklist.deliveries SET state='fenced' WHERE project_id=$1 AND message_id<>$2",
    )
    .bind(PROJECT)
    .bind(first_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (status, body) = fixture.request(route, "").await;
    assert_eq!(status, 200);
    let data: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(data["data"]["messages"][0]["id"], first_id);
    assert_eq!(
        data["data"]["deliveries"][0]["message"],
        data["data"]["messages"][0]
    );
    let over = BOUNDED_RAW_BYTES / 2 + 1;
    sqlx::query(
        "UPDATE checklist.messages SET body=repeat('x',$2),content_source='not-json' WHERE id=$1",
    )
    .bind(first_id)
    .bind(i32::try_from(over).unwrap())
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (status, body) = fixture.request(route, "").await;
    assert_eq!(status, 413);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "RESULT_TOO_LARGE"
    );
    sqlx::query(
        "UPDATE checklist.messages SET body='carried body',content_source=NULL WHERE id=$1",
    )
    .bind(first_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let rows = (BOUNDED_RAW_BYTES / 200) as i32 + 10_000;
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details)
         SELECT 'malformed-'||n,$1,'malformed_delivery',1,'{}' FROM generate_series(1,$2) AS n",
    )
    .bind(PROJECT)
    .bind(rows)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (status, body) = fixture.request(route, "").await;
    assert_eq!(status, 413);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "RESULT_TOO_LARGE"
    );
}

async fn seed_notes(fixture: &Fixture, sender: &str) -> Value {
    // Both transports must fit the complete reply. Deliveries after the byte bound
    // deliberately include an unparseable carried content row.
    let first = send_note(fixture, sender, REVIEWER, &"\x07".repeat(31_000)).await;
    let extra = BOUNDED_RAW_BYTES / 350_000 + 2;
    for _ in 0..extra {
        send_note(fixture, sender, REVIEWER, &"\x07".repeat(31_000)).await;
    }
    for _ in 0..10 {
        send_note(fixture, sender, REVIEWER, "Small carried note").await;
    }
    let later = send_note(fixture, sender, REVIEWER, "Late malformed projection").await;
    sqlx::query("UPDATE checklist.messages SET content_source='not-json' WHERE id=$1")
        .bind(later["data"]["id"].as_str().unwrap())
        .execute(&fixture.pool)
        .await
        .unwrap();
    first
}
