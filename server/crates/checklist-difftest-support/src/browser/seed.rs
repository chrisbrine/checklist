use crate::identity::Fixture;

pub async fn seed_tickets(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order)
            SELECT id,'ready',1,'Ready','queued',1 FROM checklist.projects;
         INSERT INTO checklist.epics (project_id,id,key,revision,name)
            SELECT id,'epic','ID-E1',1,'Fixture Epic' FROM checklist.projects;
         INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,title,readiness)
          VALUES ('project-identity','ticket-one','ID-1',1,'epic','ready','First','ready'),
                 ('other-project','outside','ID-1',1,'epic','ready','Private','ready'),
                 ('project-identity','ticket-two','ID-2',1,'epic','ready','Second','ready');",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}
