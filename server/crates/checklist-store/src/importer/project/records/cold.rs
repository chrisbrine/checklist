use super::{Record, opt_pg_text, pg_text, split};
use crate::importer::{Error, Importer, Result, digest_text, project::Page};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn manifest(db: &mut PgConnection, record: &Record<'_>) -> Result<()> {
    let row = record.body;
    let digest = digest_text(pg_text(&row["digest"])?)?;
    let (inline, payload) = split(db, row).await?;
    sqlx::query(
        "INSERT INTO checklist.manifests (project_id,id,revision,task_id,attempt_id,digest,
            acceptance_revision,policy_revision,created_at,details,payload_id)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,COALESCE($10,'{}'::jsonb),$11)",
    )
    .bind(record.project)
    .bind(record.id)
    .bind(record.revision)
    .bind(pg_text(&row["task_id"])?)
    .bind(opt_pg_text(&row["attempt_id"])?)
    .bind(&digest[..])
    .bind(
        row["acceptance_revision"]
            .as_i64()
            .ok_or(Error::Unproved("manifest acceptance revision"))?,
    )
    .bind(row["policy_revision"].as_i64())
    .bind(super::optional_time(&row["created_at"])?)
    .bind(inline)
    .bind(payload)
    .execute(&mut *db)
    .await?;
    if let Some(contributors) = row["contributors"].as_array() {
        for (ordinal, contributor) in contributors.iter().enumerate() {
            sqlx::query(
                "INSERT INTO checklist.manifest_contributors (project_id,manifest_id,ordinal,principal,
                    session_id,execution_domain,snapshot) VALUES ($1,$2,$3,$4,$5,$6,$7)",
            ).bind(record.project).bind(record.id).bind(ordinal as i32)
                .bind(opt_pg_text(&contributor["principal"])?).bind(opt_pg_text(&contributor["session_id"])?)
                .bind(opt_pg_text(&contributor["execution_domain"])?).bind(contributor)
                .execute(&mut *db).await?;
        }
    }
    Ok(())
}

pub(super) async fn membership(db: &mut PgConnection, record: &Record<'_>) -> Result<()> {
    let row = record.body;
    let triage = pg_text(&row["triage_id"])?;
    let task = pg_text(&row["task_id"])?;
    let source = load_exit(db, record.id).await?;
    let empty = Value::Null;
    let exit = source.as_ref().unwrap_or(&empty);
    if !exit.is_null()
        && (exit["project_id"].as_str() != record.project
            || exit["triage_id"] != triage
            || exit["task_id"] != task)
    {
        return Err(Error::Conflict("Triage membership exit scope"));
    }
    let details = json!({"interval":row,"exit":exit});
    sqlx::query(
        "INSERT INTO checklist.triage_memberships (project_id,id,revision,triage_id,task_id,
            joined_at,exited_at,exit_id,exit_reason,actor,details)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
    )
    .bind(record.project)
    .bind(record.id)
    .bind(record.revision)
    .bind(triage)
    .bind(task)
    .bind(super::optional_time(&row["joined_at"])?)
    .bind(super::optional_time(&exit["exited_at"])?)
    .bind(opt_pg_text(&exit["id"])?)
    .bind(opt_pg_text(&exit["reason"])?)
    .bind(opt_pg_text(&row["actor"])?)
    .bind(details)
    .execute(db)
    .await?;
    Ok(())
}

// The exit family is small. Build the lookup once while staging its typed data.
async fn load_exit(db: &mut PgConnection, interval: &str) -> Result<Option<Value>> {
    let rows: Vec<Value> =
        sqlx::query_scalar("SELECT d FROM pg_temp.move_membership_exits WHERE interval=$1 LIMIT 2")
            .bind(interval)
            .fetch_all(db)
            .await?;
    if rows.len() > 1 {
        return Err(Error::Conflict("duplicate Triage interval exit"));
    }
    Ok(rows.into_iter().next())
}

impl Importer {
    pub(in crate::importer::project) async fn project_orchestrations(
        &self,
        db: &mut PgConnection,
    ) -> Result<()> {
        let mismatched: bool = sqlx::query_scalar(
            "SELECT EXISTS (
               WITH expected AS (
                 SELECT t.project_id,t.id AS triage,
                    coalesce(m.value->>'task_id',m.value #>> '{}') AS task
                 FROM checklist.triages t CROSS JOIN LATERAL jsonb_array_elements(
                    CASE WHEN coalesce(jsonb_array_length(t.details->'members'),0)>0 THEN t.details->'members'
                         ELSE coalesce(t.details->'task_ids','[]'::jsonb) END) m
               ), actual AS (
                 SELECT project_id,triage_id AS triage,task_id AS task FROM checklist.triage_memberships
                 WHERE exited_at IS NULL
               ) (SELECT * FROM expected EXCEPT SELECT * FROM actual)
                 UNION ALL (SELECT * FROM actual EXCEPT SELECT * FROM expected)
             ) OR EXISTS (
                SELECT FROM pg_temp.move_membership_exits e
                WHERE NOT EXISTS (SELECT FROM checklist.triage_memberships m WHERE m.id=e.interval AND m.exit_id=e.d->>'id')
             )",
        ).fetch_one(&mut *db).await?;
        if mismatched {
            return Err(Error::Conflict("Triage membership projection"));
        }
        sqlx::query(
            "WITH snapshots AS (
                SELECT t.project_id,t.id AS triage_id,e.seq,0 AS priority,e.payload->'orchestration' AS d
                FROM checklist.events e
                JOIN checklist.triages t ON (t.project_id,t.id)=(e.project_id,e.entity_id)
                WHERE e.kind IN ('triage_orchestration_start','triage_orchestration_checkpoint',
                    'triage_orchestration_finish','triage_orchestration_takeover','triage_orchestration_resume',
                    'triage_orchestration_rebound','triage_orchestration_taken_over')
                UNION ALL
                SELECT t.project_id,t.id,NULL,1,h.d FROM checklist.triages t
                CROSS JOIN LATERAL jsonb_array_elements(
                    CASE WHEN jsonb_typeof(t.details->'orchestration_history')='array'
                         THEN t.details->'orchestration_history' ELSE '[]'::jsonb END) h(d)
                UNION ALL
                SELECT project_id,id,NULL,2,details->'orchestration' FROM checklist.triages
            ), latest AS (
                SELECT DISTINCT ON (project_id,triage_id,d->>'id') project_id,triage_id,d,
                       (d->>'revision')::bigint AS revision
                FROM snapshots WHERE jsonb_typeof(d)='object'
                ORDER BY project_id,triage_id,d->>'id',(d->>'revision')::bigint DESC NULLS LAST,
                         priority DESC,seq DESC NULLS LAST
            )
            INSERT INTO checklist.triage_orchestrations (project_id,id,revision,triage_id,
                session_id,authorization_generation,state,started_at,ended_at,prior_id,details)
            SELECT project_id,d->>'id',coalesce(revision,1),triage_id,d->>'session_id',
                coalesce(g.mapped,1),
                CASE WHEN d->>'finished_at' IS NULL THEN 'fenced' ELSE d->>'state' END,
                (d->>'started_at')::timestamptz,coalesce((d->>'finished_at')::timestamptz,$1),
                d->>'previous_orchestration_id',d
            FROM latest
            LEFT JOIN pg_temp.move_generations g ON
                (g.session,g.source)=(d->>'session_id',d->>'session_authorization_generation')",
        )
        .bind(self.bundle.captured_at)
        .execute(&mut *db)
        .await?;
        Ok(())
    }

    pub(super) async fn prepare_memberships(&self, db: &mut PgConnection) -> Result<()> {
        sqlx::query("CREATE TEMP TABLE move_membership_exits (interval text PRIMARY KEY,d jsonb NOT NULL) ON COMMIT DROP")
            .execute(&mut *db).await?;
        let mut page = Page::new("records/records--triage_membership_exit.ndjson");
        while let Some(lines) = page.next(db).await? {
            for row in lines {
                let details = &row.body["data"];
                sqlx::query(
                    "INSERT INTO pg_temp.move_membership_exits (interval,d) VALUES ($1,$2)",
                )
                .bind(pg_text(&details["membership_id"])?)
                .bind(details)
                .execute(&mut *db)
                .await?;
            }
        }
        Ok(())
    }
}

pub(super) async fn cold(db: &mut PgConnection, family: &str, source: &Record<'_>) -> Result<()> {
    let sql = match family {
        "review_request" => include_str!("../sql/review_request.sql"),
        "review" => include_str!("../sql/review.sql"),
        "finding" => include_str!("../sql/finding.sql"),
        "batch" => include_str!("../sql/batch.sql"),
        "import_record" => include_str!("../sql/import_record.sql"),
        "direction_disposition" => include_str!("../sql/direction.sql"),
        "handoff" => include_str!("../sql/handoff.sql"),
        "recipient_target" => include_str!("../sql/recipient_target.sql"),
        _ => unreachable!("closed list of typed mappings"),
    };
    let query = sqlx::query(sql)
        .bind(source.id)
        .bind(source.project)
        .bind(source.revision)
        .bind(source.ordinal)
        .bind(source.body)
        .bind(family);
    if family == "batch" {
        query.fetch_one(db).await?;
    } else if query.execute(db).await?.rows_affected() != 1 {
        return Err(Error::Unproved("same-project typed record"));
    }
    Ok(())
}
