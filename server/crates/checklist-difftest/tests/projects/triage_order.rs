use super::*;
use crate::identity_fixture::PROJECT;

pub(crate) async fn triage_member_ordering() {
    let server = Server::start().await;
    seed_interleaved_triage(&server.fixture.pool).await;
    let cases = [
        ("manual", json!(["a1", "a2", "r1", "r2", "q1", "q2", "b1"])),
        (
            "updated_desc",
            json!(["a2", "a1", "r2", "r1", "q2", "q1", "b1"]),
        ),
        (
            "priority",
            json!(["a1", "a2", "r2", "r1", "q1", "q2", "b1"]),
        ),
    ];
    for (order, expected) in cases {
        let view = json!({
            "surface": "tickets", "status_filter": "all", "tag_filter": "all",
            "group_by": "status", "order_by": order,
        });
        let page = server
            .invoke("task_list", &json!({"project_id": PROJECT, "view": view}))
            .await;
        let triage = &page["data"]["tickets_page"]["triages"][0];
        assert_eq!(triage["page_member_ids"], expected, "order={order}");
        let counts: Vec<&str> = triage["member_status_counts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["category"].as_str().unwrap())
            .collect();
        assert_eq!(counts, vec!["active", "review", "queued", "blocked"]);
    }
}

async fn seed_interleaved_triage(pool: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Synthetic')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,name,1,name,name,ordinal FROM unnest(ARRAY['queued','active','review','blocked','done'])
         WITH ORDINALITY AS s(name,ordinal)",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,'triage-1','ID-T1',1,'Pass 1')",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    insert_triage_tickets(pool).await;
}

async fn insert_triage_tickets(pool: &sqlx::PgPool) {
    let rows = [
        ("q2", "ID-10", "queued", "low", "10:01:00Z", "10:10:00Z"),
        ("a2", "ID-12", "active", "normal", "10:02:00Z", "10:09:00Z"),
        ("r2", "ID-11", "review", "urgent", "10:03:00Z", "10:08:00Z"),
        ("a1", "ID-9", "active", "high", "10:00:00Z", "10:06:00Z"),
        ("q1", "ID-8", "queued", "urgent", "10:00:00Z", "10:05:00Z"),
        ("b1", "ID-14", "blocked", "normal", "10:05:00Z", "10:04:00Z"),
        ("r1", "ID-7", "review", "normal", "10:01:00Z", "10:03:00Z"),
    ];
    for (i, (id, key, status, prio, created, updated)) in rows.into_iter().enumerate() {
        let created = format!("2026-12-10T{created}");
        let updated = format!("2026-12-10T{updated}");
        sqlx::query(
            "INSERT INTO checklist.tickets
            (project_id,id,key,revision,epic_id,status_id,title,readiness,kind,priority,created_at,updated_at,details)
            VALUES($1,$2,$3,1,'epic',$4,$2,'ready','question',$5,$6::timestamptz,$7::timestamptz,'{\"acceptance_revision\":1,\"acceptance\":[]}')",
        )
        .bind(PROJECT)
        .bind(id)
        .bind(key)
        .bind(status)
        .bind(prio)
        .bind(created)
        .bind(updated)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.triage_memberships
            (project_id,id,revision,triage_id,task_id,joined_at,actor)
            VALUES($1,$2,1,'triage-1',$3,statement_timestamp(),'owner')",
        )
        .bind(PROJECT)
        .bind(format!("m-{i}"))
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }
}
