use super::{
    pages::{Rows, Window},
    *,
};
use std::collections::HashMap;

pub(super) async fn detail(db: &mut PgConnection, scope: &Scope<'_>) -> Result<Value, Error> {
    let project = scope.project()?;
    match scope.kind {
        ReadKind::Project => detail!(Project, project_detail(db, project).await?),
        ReadKind::Policy => detail!(Policy, policy(db, project).await?),
        ReadKind::Taxonomy => {
            let revision: String = sqlx::query_scalar(
                "SELECT taxonomy_revision::text FROM checklist.projects WHERE id=$1",
            )
            .bind(project)
            .fetch_one(&mut *db)
            .await?;
            let (statuses, tags) = taxonomy(db, &[project]).await?;
            detail!(
                Taxonomy,
                json!({"project_id":project,"revision":revision,"statuses":statuses,"tags":tags})
            )
        }
        _ => Err(Error::InvalidInput),
    }
}

async fn project_detail(db: &mut PgConnection, p: &str) -> Result<Value, Error> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('id',p.id,'selector','p1_' || encode(convert_to(p.id,'UTF8'),'hex'),
           'revision',p.revision::text,'name',p.name,'archived',p.archived,
           'brief',COALESCE(p.details->>'brief',''),
           'pinned_decisions',COALESCE((SELECT jsonb_agg(jsonb_build_object('id',pin->>'id','text',pin->>'body'))
             FROM jsonb_array_elements(CASE WHEN jsonb_typeof(p.details->'pinned_decisions')='array'
                THEN p.details->'pinned_decisions' ELSE '[]'::jsonb END) pin
             WHERE pin->>'id' IS NOT NULL AND pin->>'body' IS NOT NULL),'[]'::jsonb),
           'icon',(SELECT jsonb_build_object('object_id',o.id,'version',o.object_version::text,'sha256',encode(o.sha256,'hex'))
              FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
              WHERE r.project_id=p.id AND r.ref_kind='project' AND r.ref_id=p.id AND r.representation='icon' AND r.active
                AND o.project_id=p.id AND o.state='available' ORDER BY o.object_version DESC,o.id LIMIT 1))
         FROM checklist.projects p WHERE p.id=$1")
        .bind(p).fetch_optional(db).await?.ok_or(Error::NotFound)
}

async fn policy(db: &mut PgConnection, p: &str) -> Result<Value, Error> {
    let (revision, raw, text): (String, Value, String) = sqlx::query_as(
        "SELECT policy_revision::text,COALESCE(details->'policy','{}'::jsonb),
         COALESCE(details->'policy'->>'text',details->'policy'->>'instructions','')
         FROM checklist.projects WHERE id=$1",
    )
    .bind(p)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    let effective = checklist_store_projects::effective_policy(&raw, "work");
    let rules: Vec<_> = effective["required_gates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let roles: Vec<_> = ["coordinator", "implementer", "reviewer"]
        .into_iter()
        .map(|role| {
            let policy = &effective["roles"][role];
            json!({"role":role,"providers":strings(&policy["providers"]),
            "preferred_provider":policy["preferred_provider"].as_str()})
        })
        .collect();
    Ok(
        json!({"project_id":p,"revision":revision,"text":text,"rules":rules,
        "routing_preset":effective["routing_preset"],"allowed_providers":strings(&effective["allowed_providers"]),
        "roles":roles,"review_batch_policy":effective["review_batch_policy"]}),
    )
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

pub(super) async fn taxonomy(
    db: &mut PgConnection,
    ids: &[&str],
) -> Result<(Vec<Value>, Vec<Value>), Error> {
    let statuses = taxa(db, ids, "statuses", "category", 10_000).await?;
    let tags = taxa(db, ids, "tags", "NULL::text", 10_000).await?;
    Ok((statuses, tags))
}

pub(super) async fn inline_taxonomy(
    db: &mut PgConnection,
    ids: &[&str],
    limit: usize,
) -> Result<(Vec<Value>, Vec<Value>), Error> {
    let statuses = taxa_bounded(db, ids, "statuses", "category", limit).await?;
    let tags = taxa_bounded(db, ids, "tags", "NULL::text", limit).await?;
    Ok((statuses, tags))
}

async fn taxa(
    db: &mut PgConnection,
    ids: &[&str],
    table: &str,
    category: &str,
    max_rows: usize,
) -> Result<Vec<Value>, Error> {
    let fetch = max_rows + 1;
    let query = format!("SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name,
      'revision',revision::text,'category',{category},'color',color,'sort_order',sort_order::text,'retired',retired)
      FROM checklist.{table} WHERE project_id=ANY($1::text[]) ORDER BY sort_order,project_id,id LIMIT {fetch}");
    facet_rows(db, ids, query, max_rows)
        .await?
        .into_iter()
        .map(|row| typed!(Taxon, row))
        .collect()
}

async fn taxa_bounded(
    db: &mut PgConnection,
    ids: &[&str],
    table: &str,
    category: &str,
    limit: usize,
) -> Result<Vec<Value>, Error> {
    let query = format!("SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name,
      'revision',revision::text,'category',{category},'color',color,'sort_order',sort_order::text,'retired',retired)
      FROM checklist.{table} WHERE project_id=ANY($1::text[]) ORDER BY sort_order,project_id,id LIMIT {limit}");
    let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(ids)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(|row| typed!(Taxon, row)).collect()
}

pub(super) async fn page(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Rows, Error> {
    let project = scope.project()?;
    match (scope.kind, scope.object.as_deref()) {
        (ReadKind::Epics, _) => epics(db, project, window).await.map(Into::into),
        (ReadKind::Triages, Some(id)) => {
            let triage = triage(db, project, id).await?;
            let rows = super::tickets::triage_members(db, project, id, window).await?;
            Ok(Rows {
                rows,
                metadata: json!({"triage":triage}),
                keys: None,
            })
        }
        (ReadKind::Triages, None) => triage_rows(db, project, None, window).await.map(Into::into),
        _ => Err(Error::InvalidInput),
    }
}

async fn epics(db: &mut PgConnection, project: &str, window: &Window) -> Result<Vec<Value>, Error> {
    let rows = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',e.id,'project_id',e.project_id,'key',e.key,'title',e.name,
            'summary',COALESCE(e.details->>'summary',e.details->>'brief',''),'revision',e.revision::text,
            'archived',e.archived,'status',COALESCE(e.details->>'status',CASE WHEN e.archived THEN 'archived' ELSE 'active' END),
            'ticket_count',(SELECT count(*)::text FROM checklist.tickets t
             WHERE t.project_id=e.project_id AND t.epic_id=e.id AND NOT t.trashed AND NOT t.purged))
         FROM checklist.epics e WHERE e.project_id=$1 ORDER BY e.storage_order LIMIT $2 OFFSET $3")
        .bind(project).bind(window.fetch()).bind(window.offset).fetch_all(db).await?;
    rows.into_iter().map(|row| typed!(Epic, row)).collect()
}

pub(super) async fn triage(db: &mut PgConnection, project: &str, id: &str) -> Result<Value, Error> {
    triage_rows(
        db,
        project,
        Some(id),
        &Window {
            limit: 1,
            offset: 0,
            cursor_bytes: None,
        },
    )
    .await?
    .pop()
    .ok_or(Error::NotFound)
}

const TRIAGE_PROJECTION: &str = "jsonb_build_object('id',g.id,'project_id',g.project_id,'key',g.key,'name',g.name,
       'purpose',COALESCE(g.details->>'purpose',''),'revision',g.revision::text,'archived',g.archived,
       'member_count',members.total::text,'status_state',CASE WHEN members.total=0 THEN 'empty'
          WHEN members.uniform THEN 'uniform' ELSE 'mixed' END,
       'status_name',CASE WHEN members.uniform THEN members.label END,
       'orchestrator',(SELECT jsonb_build_object('label',COALESCE(o.details->>'actor_display',s.details->>'label','Agent'),
          'provider',s.provider,'current',s.authorization_generation=o.authorization_generation AND s.ended_at IS NULL)
          FROM checklist.triage_orchestrations o JOIN checklist.sessions s ON s.id=o.session_id
          WHERE o.project_id=g.project_id AND o.triage_id=g.id AND o.ended_at IS NULL LIMIT 1))";

const TRIAGE_MEMBERS: &str = "CROSS JOIN LATERAL (
        SELECT count(*) total,count(DISTINCT t.status_id)=1 uniform,min(s.name) label
        FROM checklist.triage_memberships m JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
        JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
        WHERE m.project_id=g.project_id AND m.triage_id=g.id AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged
     ) members";

pub(super) async fn triage_many(
    db: &mut PgConnection,
    keys: &[(&str, &str)],
) -> Result<HashMap<(String, String), Value>, Error> {
    let sql = format!(
        "SELECT g.project_id,g.id,{TRIAGE_PROJECTION}
         FROM unnest($1::text[],$2::text[]) AS req(project_id,id)
         JOIN checklist.triages g ON (g.project_id,g.id)=(req.project_id,req.id)
         {TRIAGE_MEMBERS}"
    );
    keyed_batch(db, keys, sql, |row| typed!(Triage, row)).await
}

async fn triage_rows(
    db: &mut PgConnection,
    project: &str,
    id: Option<&str>,
    window: &Window,
) -> Result<Vec<Value>, Error> {
    let sql = format!(
        "SELECT {TRIAGE_PROJECTION} FROM checklist.triages g {TRIAGE_MEMBERS}
         WHERE g.project_id=$1 AND ($2::text IS NULL OR g.id=$2)
         ORDER BY g.storage_order LIMIT $3 OFFSET $4"
    );
    let rows = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(project)
        .bind(id)
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(|row| typed!(Triage, row)).collect()
}
