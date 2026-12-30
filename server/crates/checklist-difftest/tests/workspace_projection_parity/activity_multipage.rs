//! CL-1005 Round 1 Rework: 4-page bidirectional Activity pagination (`owner_inbox`)
//! across multiple monthly partitions, an empty gap partition, and exact timestamp ties.
use super::activity::{Reader, data, open_reader};
use super::{Fixture, PROJECT, Uuid};
use serde_json::{Value, json};
use sqlx::PgPool;

const PARTITIONS_SQL: &str = "
CREATE TABLE IF NOT EXISTS checklist.events_2025_09 PARTITION OF checklist.events
    FOR VALUES FROM ('2025-09-01 00:00:00+00') TO ('2025-10-01 00:00:00+00');
CREATE TABLE IF NOT EXISTS checklist.events_2025_10 PARTITION OF checklist.events
    FOR VALUES FROM ('2025-10-01 00:00:00+00') TO ('2025-11-01 00:00:00+00');
CREATE TABLE IF NOT EXISTS checklist.events_2025_11 PARTITION OF checklist.events
    FOR VALUES FROM ('2025-11-01 00:00:00+00') TO ('2025-12-01 00:00:00+00');
CREATE TABLE IF NOT EXISTS checklist.events_2025_12 PARTITION OF checklist.events
    FOR VALUES FROM ('2025-12-01 00:00:00+00') TO ('2026-01-01 00:00:00+00');
";

async fn seed_eight_events(pool: &PgPool) {
    sqlx::raw_sql(PARTITIONS_SQL).execute(pool).await.unwrap();
    let fixtures = [
        (601_i64, "2025-09-10T10:00:00Z", "R1"),
        (602, "2025-09-20T10:00:00Z", "R2"),
        (603, "2025-11-15T10:00:00Z", "R3-tie-lo"),
        (604, "2025-11-15T10:00:00Z", "R4-tie-hi"),
        (605, "2025-11-25T10:00:00Z", "R5"),
        (606, "2025-12-01T00:00:00Z", "R6-month-edge"),
        (607, "2025-12-10T10:00:00Z", "R7"),
        (608, "2025-12-20T10:00:00Z", "R8"),
    ];
    for (seq, at, reason) in fixtures {
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO checklist.event_ids(id,seq,occurred_at) VALUES($1,$2,$3::timestamptz)")
            .bind(&id)
            .bind(seq)
            .bind(at)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO checklist.events(seq,occurred_at,id,project_id,entity_id,actor,kind,
                entity_kind,entity_revision,visibility,payload)
             VALUES($1,$2::timestamptz,$3,$4,$4,'fixture-owner','task_completed','project',1,'project',$5)",
        )
        .bind(seq)
        .bind(at)
        .bind(&id)
        .bind(PROJECT)
        .bind(json!({"reason": reason}))
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE checklist.installation SET event_head = GREATEST(event_head, 608)")
        .execute(pool)
        .await
        .unwrap();
}

async fn owner_page(read: &Reader, cursor: Option<&str>) -> Value {
    let mut url = read.url.clone();
    url.query_pairs_mut().extend_pairs([
        ("surface", "activity"),
        ("project_id", PROJECT),
        ("limit", "2"),
    ]);
    if let Some(tok) = cursor {
        url.query_pairs_mut().append_pair("cursor", tok);
    }
    let resp = read
        .client
        .get(url)
        .bearer_auth(&read.bearer)
        .send()
        .await
        .unwrap();
    data(resp).await
}

fn reasons(page: &Value) -> Vec<String> {
    page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["data"]["reason"].as_str().unwrap().to_owned())
        .collect()
}

async fn walk_owner_forward(read: &Reader, expected: &[&[&str]; 4]) -> String {
    let mut next_tok: Option<String> = None;
    let mut p4_prev = String::new();
    for (idx, want) in expected.iter().enumerate() {
        let page = owner_page(read, next_tok.as_deref()).await;
        assert_eq!(page["total"], 8, "forward page {}", idx + 1);
        assert_eq!(reasons(&page), *want, "forward page {}", idx + 1);
        assert_eq!(page["has_more"], idx < 3, "forward has_more {}", idx + 1);
        assert_eq!(page["previous_cursor"].is_string(), idx > 0);
        next_tok = page["next_cursor"].as_str().map(str::to_owned);
        assert_eq!(next_tok.is_some(), idx < 3);
        if idx == 3 {
            p4_prev = page["previous_cursor"].as_str().unwrap().to_owned();
        }
    }
    p4_prev
}

async fn walk_owner_backward(read: &Reader, start_prev: String, expected: &[&[&str]; 4]) -> String {
    let mut prev_tok = start_prev;
    let mut back_p3_next = String::new();
    for idx in [2usize, 1, 0] {
        let page = owner_page(read, Some(&prev_tok)).await;
        assert_eq!(page["total"], 8, "backward page {}", idx + 1);
        assert_eq!(reasons(&page), expected[idx], "backward page {}", idx + 1);
        assert_eq!(page["has_more"], true);
        if idx == 2 {
            back_p3_next = page["next_cursor"].as_str().unwrap().to_owned();
        }
        if idx > 0 {
            prev_tok = page["previous_cursor"].as_str().unwrap().to_owned();
        } else {
            assert_eq!(page["previous_cursor"], Value::Null, "P1 has no prev");
        }
    }
    back_p3_next
}

async fn walk_owner_four_pages(read: &Reader) {
    let expected: [&[&str]; 4] = [
        &["R8", "R7"],
        &["R6-month-edge", "R5"],
        &["R4-tie-hi", "R3-tie-lo"],
        &["R2", "R1"],
    ];
    let p4_prev = walk_owner_forward(read, &expected).await;
    let back_p3_next = walk_owner_backward(read, p4_prev, &expected).await;
    let p4_again = owner_page(read, Some(&back_p3_next)).await;
    assert_eq!(reasons(&p4_again), expected[3]);
    assert_eq!(p4_again["has_more"], false);
    assert_eq!(p4_again["next_cursor"], Value::Null);
}

#[checklist_test_pg::pg_test]
async fn owner_activity_walks_four_pages_forward_and_backward_with_ties() {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    seed_eight_events(&fixture.pool).await;
    let (read, server) = open_reader(&fixture).await;
    walk_owner_four_pages(&read).await;
    server.abort();
}
