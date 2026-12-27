use super::*;

pub(super) async fn taxonomy_detail(
    db: &mut PgConnection,
    project: &str,
    revision: &str,
) -> Result<Value, Error> {
    let (statuses, tags) = checklist_store_ticket_browser::facets::taxonomy(db, &[project]).await?;
    detail!(
        Taxonomy,
        json!({"project_id":project,"revision":revision,"statuses":statuses,"tags":tags})
    )
}

pub(super) async fn detail(db: &mut PgConnection, scope: &Scope<'_>) -> Result<Value, Error> {
    let project = scope.project()?;
    match scope.kind {
        ReadKind::Project => {
            let label = if scope.reader.is_owner() && scope.query.has("view") {
                checklist_store_projects::workspace::current(db, project, false)
                    .await?
                    .map(|w| w.label)
            } else {
                None
            };
            checklist_store_workspace_overview::project_detail(
                db,
                project,
                scope.query,
                dispatch::audience(scope),
                label,
                checklist_store_projects::effective_policy,
            )
            .await
        }
        ReadKind::Policy => detail!(Policy, policy(db, project).await?),
        _ => Err(Error::InvalidInput),
    }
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
