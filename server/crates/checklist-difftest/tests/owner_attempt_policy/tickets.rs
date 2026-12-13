use super::*;

pub(super) async fn seed_tickets(db: &mut PgConnection) {
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'queued',1,'Queued','queued',0),($1,'active',1,'Active','active',1),
              ($1,'review',1,'Review','review',2)",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'epic','ID-E1',1,'Fixture')",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness,assigned_owner)
        VALUES($1,$2,'ID-1',1,'epic','queued','Owner work','work','ready',true),
              ($1,$3,'ID-2',1,'epic','review','Prior review','work','ready',false)")
        .bind(PROJECT).bind(WORK).bind(REVIEW).execute(db).await.unwrap();
}
