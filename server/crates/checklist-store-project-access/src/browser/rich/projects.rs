use super::{
    pages::{Rows, Window},
    *,
};
use std::collections::HashMap;

pub(super) const ICON_SQL: &str =
    "SELECT jsonb_build_object('object_id',o.id,'version',o.object_version::text,'sha256',encode(o.sha256,'hex'))
     FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
     WHERE r.project_id=p.id AND r.ref_kind='project' AND r.ref_id=p.id AND r.representation='icon' AND r.active
       AND o.project_id=p.id AND o.state='available' ORDER BY o.object_version DESC,o.id LIMIT 1";

pub(super) async fn taxonomy_detail(db: &mut PgConnection, project: &str, revision: &str) -> Result<Value, Error> {
    let (statuses, tags) = taxonomy(db, &[project]).await?;
    detail!(Taxonomy, json!({"project_id":project,"revision":revision,"statuses":statuses,"tags":tags}))
}

pub(super) async fn detail(db: &mut PgConnection, scope: &Scope<'_>) -> Result<Value, Error> {
    let project = scope.project()?;
    match scope.kind {
        ReadKind::Project => detail!(Project, project_detail(db, project).await?),
        ReadKind::Policy => detail!(Policy, policy(db, project).await?),
        _ => Err(Error::InvalidInput),
    }
}

async fn project_detail(db: &mut PgConnection, p: &str) -> Result<Value, Error> {
    sqlx::query_scalar(include_str!("projects_detail.sql"))
        .bind(p)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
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
    let rules = strings(&effective["required_gates"]);
    let roles: Vec<_> = ["coordinator", "implementer", "reviewer"]
        .into_iter()
        .map(|role| {
            let policy = &effective["roles"][role];
            json!({"role":role,"providers":strings(&policy["providers"]),
            "preferred_provider":policy["preferred_provider"].as_str()})
        })
        .collect();
    Ok(json!({"project_id":p,"revision":revision,"text":text,"rules":rules,
        "routing_preset":effective["routing_preset"],"allowed_providers":strings(&effective["allowed_providers"]),
        "roles":roles,"review_batch_policy":effective["review_batch_policy"]}))
}

fn strings(value: &Value) -> Vec<&str> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

const STATUSES_SQL: &str = "SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name,
  'revision',revision::text,'category',category,'color',color,'sort_order',sort_order::text,'retired',retired)
  FROM checklist.statuses WHERE project_id=ANY($1::text[]) ORDER BY sort_order,project_id,id LIMIT $2";

const TAGS_SQL: &str = "SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name,
  'revision',revision::text,'category',NULL::text,'color',color,'sort_order',sort_order::text,'retired',retired)
  FROM checklist.tags WHERE project_id=ANY($1::text[]) ORDER BY sort_order,project_id,id LIMIT $2";

pub(super) async fn taxonomy(db: &mut PgConnection, ids: &[&str]) -> Result<(Vec<Value>, Vec<Value>), Error> {
    Ok((taxa(db, ids, STATUSES_SQL, 10_000).await?, taxa(db, ids, TAGS_SQL, 10_000).await?))
}

pub(super) async fn inline_taxonomy(db: &mut PgConnection, ids: &[&str], limit: usize) -> Result<(Vec<Value>, Vec<Value>), Error> {
    Ok((taxa_bounded(db, ids, STATUSES_SQL, limit).await?, taxa_bounded(db, ids, TAGS_SQL, limit).await?))
}

async fn taxa(db: &mut PgConnection, ids: &[&str], query: &'static str, max_rows: usize) -> Result<Vec<Value>, Error> {
    facet_rows(db, ids, query, max_rows).await?.into_iter().map(|row| typed!(Taxon, row)).collect()
}

async fn taxa_bounded(db: &mut PgConnection, ids: &[&str], query: &'static str, limit: usize) -> Result<Vec<Value>, Error> {
    let rows: Vec<Value> = sqlx::query_scalar(query).bind(ids).bind(limit as i64).fetch_all(db).await?;
    rows.into_iter().map(|row| typed!(Taxon, row)).collect()
}

pub(super) async fn page(db: &mut PgConnection, scope: &Scope<'_>, window: &Window) -> Result<Rows, Error> {
    let project = scope.project()?;
    match (scope.kind, scope.object.as_deref()) {
        (ReadKind::Epics, _) => epics(db, project, window).await.map(Into::into),
        (ReadKind::Triages, Some(id)) => {
            let triage = triage(db, project, id).await?;
            let rows = super::tickets::triage_members(db, project, id, window).await?;
            Ok(Rows { rows, metadata: json!({"triage":triage}), keys: None })
        }
        (ReadKind::Triages, None) => triage_rows(db, project, None, window).await.map(Into::into),
        _ => Err(Error::InvalidInput),
    }
}

async fn epics(db: &mut PgConnection, project: &str, window: &Window) -> Result<Vec<Value>, Error> {
    let rows = sqlx::query_scalar(include_str!("projects_epics.sql"))
        .bind(project).bind(window.fetch()).bind(window.offset).fetch_all(db).await?;
    rows.into_iter().map(|row| typed!(Epic, row)).collect()
}

pub(super) async fn triage(db: &mut PgConnection, project: &str, id: &str) -> Result<Value, Error> {
    triage_rows(db, project, Some(id), &Window { limit: 1, offset: 0, cursor_bytes: None }).await?.pop().ok_or(Error::NotFound)
}

pub(super) async fn triage_many(db: &mut PgConnection, keys: &[(&str, &str)]) -> Result<HashMap<(String, String), Value>, Error> {
    keyed_batch(db, keys, include_str!("projects_triage_many.sql").to_owned(), |row| typed!(Triage, row)).await
}

async fn triage_rows(db: &mut PgConnection, project: &str, id: Option<&str>, window: &Window) -> Result<Vec<Value>, Error> {
    let rows = sqlx::query_scalar(include_str!("projects_triage_rows.sql"))
        .bind(project).bind(id).bind(window.fetch()).bind(window.offset).fetch_all(db).await?;
    rows.into_iter().map(|row| typed!(Triage, row)).collect()
}
