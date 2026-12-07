//! Private operator grants for a writable move whose semantic cutoff has passed.

use super::*;
use checklist_store_core::{begin_exclusive, mark_semantic};
use std::collections::BTreeSet;

const PLAN_PATH: &str = "/run/checklist-owner-project-grants.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    server_id: Uuid,
    incarnation: Uuid,
    owner_principal: String,
    owner_device: String,
    owner_generation: i64,
    owner_key_fingerprint: Digest,
    projects: Vec<Project>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    project_id: String,
    revoked_generation: Option<i64>,
}

impl Plan {
    fn owner(&self) -> OwnerScope<'_> {
        OwnerScope {
            principal: &self.owner_principal,
            device: &self.owner_device,
            generation: self.owner_generation,
            fingerprint: &self.owner_key_fingerprint,
        }
    }

    fn parse(bytes: &[u8], pinned: &OsStr) -> Result<Self, Box<dyn Error>> {
        if pinned.to_str() != Some(Digest::hash(bytes).to_string().as_str()) {
            return Err("owner project grants plan digest does not match".into());
        }
        let plan: Self = serde_json::from_slice(bytes).map_err(|_| "invalid owner grants plan")?;
        if plan.server_id.is_nil() || plan.incarnation.is_nil() || !plan.owner().valid() {
            return Err("invalid owner grants scope".into());
        }
        if plan.projects.is_empty() || !distinct_projects(&plan.projects) {
            return Err("invalid or duplicate owner grant project".into());
        }
        Ok(plan)
    }
}

fn distinct_projects(projects: &[Project]) -> bool {
    let mut ids = BTreeSet::new();
    projects.iter().all(|project| {
        identifier_valid(&project.project_id)
            && project.revoked_generation.is_none_or(|value| value > 0)
            && ids.insert(&project.project_id)
    })
}

/// Apply exactly the operator-approved owner grants without starting a listener.
pub async fn grant_owner_projects(path: &Path, pinned: &OsStr) -> Result<(), Box<dyn Error>> {
    let plan = Plan::parse(&protected_plan(path, PLAN_PATH)?, pinned)?;
    let settings = settings::Settings::load()?;
    if settings.server_id != Some(plan.server_id)
        || settings.store_incarnation != Some(plan.incarnation)
    {
        return Err("owner project grant settings do not match plan".into());
    }
    let pool = dependencies::database(&settings).await?;
    run_projects(&pool, &plan).await
}

async fn run_projects(pool: &PgPool, plan: &Plan) -> Result<(), Box<dyn Error>> {
    let mut failed = false;
    for project in &plan.projects {
        let id = &project.project_id;
        let result = apply(pool, plan, project).await;
        let mut output = std::io::stdout().lock();
        match result {
            Ok(outcome) => writeln!(
                output,
                "{}",
                serde_json::json!({"project_id": id, "outcome": outcome})
            )?,
            Err(error) => {
                failed = true;
                writeln!(
                    output,
                    "{}",
                    serde_json::json!({
                        "project_id": id, "outcome": "unconfirmed", "error": error.to_string()
                    })
                )?;
            }
        }
        output.flush()?;
    }
    if failed {
        return Err("one or more owner project grants could not be confirmed".into());
    }
    Ok(())
}

async fn apply(
    pool: &PgPool,
    plan: &Plan,
    project: &Project,
) -> Result<&'static str, Box<dyn Error>> {
    let mut tx = begin_exclusive(pool)
        .await
        .map_err(|_| "could not obtain bounded owner grant admission")?;
    sqlx::query("SET LOCAL synchronous_commit = on")
        .execute(&mut *tx)
        .await
        .map_err(|_| "could not require durable owner project grant")?;
    lock_installation(&mut tx, plan).await?;
    let owner = plan.owner();
    if lock_owner_project(&mut tx, &owner, &project.project_id).await? {
        return Err("owner project grant refuses archived project".into());
    }
    let outcome = grant(&mut tx, &owner, project).await?;
    tx.commit()
        .await
        .map_err(|_| "could not confirm owner grant commit")?;
    Ok(outcome)
}

async fn lock_installation(db: &mut PgConnection, plan: &Plan) -> Result<(), Box<dyn Error>> {
    sqlx::query_scalar::<_, bool>(include_str!("running/install.sql"))
        .bind(plan.server_id)
        .bind(plan.incarnation)
        .fetch_optional(db)
        .await
        .map_err(|_| "could not lock owner grant installation")?
        .ok_or("owner grant requires the named writable installation after the semantic cutoff")?;
    Ok(())
}

async fn grant(
    db: &mut PgConnection,
    owner: &OwnerScope<'_>,
    project: &Project,
) -> Result<&'static str, Box<dyn Error>> {
    let prior = sqlx::query_as::<_, (i64, bool, bool)>(include_str!("running/prior.sql"))
        .bind(&project.project_id)
        .bind(owner.device)
        .fetch_optional(&mut *db)
        .await
        .map_err(|_| "could not lock current owner project grant")?;
    match prior {
        Some((_, false, true)) => return Ok("already_granted"),
        None if project.revoked_generation.is_none() => {
            insert_owner_grant(db, &project.project_id, owner)
                .await
                .map_err(|_| "could not insert owner project grant")?;
        }
        Some((generation, true, true)) if Some(generation) == project.revoked_generation => {
            restore_grant(db, owner, project).await?;
        }
        _ => return Err("current grant scope or revoked generation does not match plan".into()),
    }
    mark_semantic(db)
        .await
        .map_err(|_| "could not mark owner grant as semantic")?;
    Ok("granted")
}

async fn restore_grant(
    db: &mut PgConnection,
    owner: &OwnerScope<'_>,
    project: &Project,
) -> Result<(), Box<dyn Error>> {
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=GREATEST(generation,$3)+1,revoked_at=NULL
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(&project.project_id)
    .bind(owner.device)
    .bind(owner.generation)
    .execute(db)
    .await
    .map_err(|_| "could not restore revoked owner project grant")?;
    Ok(())
}

#[cfg(test)]
mod tests;
