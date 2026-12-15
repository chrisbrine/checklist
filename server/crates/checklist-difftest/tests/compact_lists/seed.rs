//! CL-639 pinned fixture: 31 tickets with long briefs and acceptance, required, optional
//! and unresolved prerequisites (one ticket has six open blockers), three plan Triages, one
//! orchestrated Triage, one archived Triage and a project with a long brief and pins.
use super::*;

pub(super) const TICKETS: usize = 31;

/// Seed the fixture in `PROJECT` and return the orchestrated Triage's ID.
pub(super) async fn seed(case: &Case) -> String {
    let pool = &case.fixture.pool;
    seed_taxonomy(pool).await;
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,
            readiness,kind,priority,created_at,updated_at,details)
         SELECT $1,'cmp-'||i,'CMP-'||i,1+i%3,'fixture-epic',
            CASE WHEN i%5=0 THEN 'done' WHEN i%7=0 THEN 'active' ELSE 'queued' END,
            'Compact fixture ticket '||i,
            repeat('A long fixture brief that explains the work, its reasons and its limits. ',30),
            CASE WHEN i%9=0 THEN 'draft' ELSE 'ready' END,'work',
            CASE WHEN i%3=0 THEN 'high' ELSE 'normal' END,statement_timestamp(),statement_timestamp(),
            jsonb_build_object('acceptance_revision',1,'acceptance',jsonb_build_array(
                repeat('The first acceptance item names a measurable result. ',6),
                repeat('The second acceptance item names a measurable result. ',6),
                repeat('The third acceptance item names a measurable result. ',6)))
         FROM generate_series(1,$2) i",
    )
    .bind(PROJECT)
    .bind(TICKETS as i32 - 1)
    .execute(pool)
    .await
    .unwrap();
    seed_prerequisites(pool).await;
    seed_triages(pool).await;
    seed_project_context(pool).await;
    orchestrated_triage(case).await
}

/// The work fence, an Epic, four statuses and the done anchor ticket `cmp-0`.
async fn seed_taxonomy(pool: &sqlx::PgPool) {
    for statement in [
        "INSERT INTO checklist.project_work_fences VALUES ($1) ON CONFLICT DO NOTHING",
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'fixture-epic','ID-E1',1,'Fixture') ON CONFLICT DO NOTHING",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,name,1,name,name,position
         FROM unnest(ARRAY['queued','active','review','done']) WITH ORDINALITY s(name,position)",
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind,details)
         VALUES($1,'cmp-0','cmp-0',1,'fixture-epic','done','cmp-0','ready','question',
            '{\"acceptance_revision\":1}')",
    ] {
        sqlx::query(statement).bind(PROJECT).execute(pool).await.unwrap();
    }
}

async fn seed_prerequisites(pool: &sqlx::PgPool) {
    // A chain 2..10 (each on the one before), 20 on 11..17 (six open, 15 is Done),
    // 21 optionally on 12 and 22 on an unresolved legacy reference.
    sqlx::query(
        "INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,
            relation,required,state,created_at,details)
         SELECT $1,'rel-'||s||'-'||t,1,'cmp-'||s,'cmp-'||t,'depends_on',r,'active',
            statement_timestamp()+(t||' milliseconds')::interval,'{}'::jsonb
         FROM (SELECT i AS s,i-1 AS t,true AS r FROM generate_series(2,10) i
               UNION ALL SELECT 20,t,true FROM generate_series(11,17) t
               UNION ALL SELECT 21,12,false) edges
         UNION ALL
         SELECT $1,'rel-legacy',1,'cmp-22','legacy-old-7','depends_on',true,'unresolved',
            statement_timestamp(),'{\"target_legacy_ref\":\"OLD-7\"}'::jsonb",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_triages(pool: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,archived,created_at,updated_at,details)
         SELECT $1,'cmp-t'||k,'CMP-T'||k,k,'Compact fixture pass '||k,k=4,statement_timestamp(),
            statement_timestamp(),jsonb_build_object('purpose',
                repeat('This pass groups related fixture tickets in their delivery order. ',8))
         FROM generate_series(1,4) k",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at,details)
         SELECT $1,'cmp-m'||i,1,'cmp-t'||(1+(i-1)/9),'cmp-'||i,statement_timestamp(),
            '{\"join_reason\":\"planned\"}'::jsonb
         FROM generate_series(1,27) i",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_project_context(pool: &sqlx::PgPool) {
    sqlx::query(
        "UPDATE checklist.projects SET details=details||jsonb_build_object(
            'description',repeat('The fixture project keeps its rules in one place. ',20),
            'brief',repeat('Project brief: every change keeps the owner views unchanged. ',25),
            'pinned_decisions',(SELECT jsonb_agg(jsonb_build_object('id','pin-'||n,'revision',1,
                'title','Fixture decision '||n,'origin','agent','task_kinds','[]'::jsonb,'tag_ids','[]'::jsonb,
                'body',repeat('A pinned owner decision that every agent must read before work. ',20)))
              FROM generate_series(1,4) n))
         WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
}

/// A Triage that the root conversation orchestrates, with the last three tickets.
async fn orchestrated_triage(case: &Case) -> String {
    let args = json!({"project_id":PROJECT,"action":"start","name":"Compact orchestrated pass"});
    let (status, reply) = case.command("triage_orchestrate", &args).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let triage: String = sqlx::query_scalar(
        "SELECT id FROM checklist.triages WHERE project_id=$1 AND name='Compact orchestrated pass'",
    )
    .bind(PROJECT)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
         SELECT $1,'cmp-o'||i,1,$2,'cmp-'||i,statement_timestamp() FROM generate_series(28,30) i",
    )
    .bind(PROJECT)
    .bind(&triage)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    triage
}
