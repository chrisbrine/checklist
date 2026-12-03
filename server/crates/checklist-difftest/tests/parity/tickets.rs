use crate::{assembly::Assembly, identity_fixture::PROJECT};
use uuid::Uuid;

pub(super) async fn seed_project(server: &Assembly) {
    let mut tx = server.db.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Synthetic')")
        .bind(PROJECT).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        SELECT $1,name,1,name,name,ordinal FROM unnest(ARRAY['queued','active','review','blocked','done'])
        WITH ORDINALITY AS s(name,ordinal)").bind(PROJECT).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    server.db.store.prepare_event_window().await.unwrap();
}

pub(super) async fn queued_ticket(server: &Assembly, title: &str) -> String {
    let id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind,details)
        VALUES ($1,$2,$2,1,'epic','queued',$3,'ready','question','{\"acceptance_revision\":1,\"acceptance\":[]}')")
        .bind(PROJECT).bind(&id).bind(title).execute(&server.db.pool).await.unwrap();
    id
}
