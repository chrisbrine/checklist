use super::*;

pub(super) const ICON_SQL: &str =
    "SELECT jsonb_build_object('object_id',o.id,'version',o.object_version::text,'sha256',encode(o.sha256,'hex'))
     FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
     WHERE r.project_id=p.id AND r.ref_kind='project' AND r.ref_id=p.id AND r.representation='icon' AND r.active
       AND o.project_id=p.id AND o.state='available' ORDER BY o.object_version DESC,o.id LIMIT 1";

pub(super) async fn taxonomy_detail(
    db: &mut PgConnection,
    project: &str,
    revision: &str,
) -> Result<Value, Error> {
    let (statuses, tags) =
        checklist_store_ticket_browser::facets::taxonomy(db, &[project]).await?;
    detail!(
        Taxonomy,
        json!({"project_id":project,"revision":revision,"statuses":statuses,"tags":tags})
    )
}

pub(super) async fn detail(db: &mut PgConnection, scope: &Scope<'_>) -> Result<Value, Error> {
    let project = scope.project()?;
    match scope.kind {
        ReadKind::Project => {
            detail!(Project, project_detail(db, project, scope.query.has("more")).await?)
        }
        ReadKind::Policy => detail!(Policy, policy(db, project).await?),
        _ => Err(Error::InvalidInput),
    }
}

async fn project_detail(db: &mut PgConnection, p: &str, more: bool) -> Result<Value, Error> {
    let sql = if more {
        include_str!("projects_detail_more.sql")
    } else {
        include_str!("projects_detail.sql")
    };
    sqlx::query_scalar(sql)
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
