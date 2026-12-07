//! The private cutover operator grants one approved project after promotion.

use super::{dependencies, settings};
use checklist_domain::identity::{Digest, identifier_valid};
use serde::Deserialize;
use sqlx::{PgConnection, PgPool};
use std::{error::Error, ffi::OsStr, io::Write, path::Path};
use uuid::Uuid;

const PLAN_LIMIT: usize = 8192;
const PLAN_PATH: &str = "/run/checklist-cutover-owner-grant.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    server_id: Uuid,
    incarnation: Uuid,
    owner_principal: String,
    owner_device: String,
    owner_generation: i64,
    owner_key_fingerprint: Digest,
    project_id: String,
    approved_evidence: Digest,
}

struct OwnerScope<'a> {
    principal: &'a str,
    device: &'a str,
    generation: i64,
    fingerprint: &'a Digest,
}

impl OwnerScope<'_> {
    fn valid(&self) -> bool {
        self.generation > 0
            && self.fingerprint.as_bytes() != [0; 32]
            && identifier_valid(self.principal)
            && identifier_valid(self.device)
    }
}

impl Plan {
    fn parse(bytes: &[u8], pinned: &OsStr) -> Result<Self, Box<dyn Error>> {
        if pinned.to_str() != Some(Digest::hash(bytes).to_string().as_str()) {
            return Err("cutover owner grant plan digest does not match the release".into());
        }
        let plan: Self =
            serde_json::from_slice(bytes).map_err(|_| "invalid cutover owner grant plan")?;
        if plan.server_id.is_nil()
            || plan.incarnation.is_nil()
            || plan.approved_evidence.as_bytes() == [0; 32]
            || !plan.owner().valid()
            || !identifier_valid(&plan.project_id)
        {
            return Err("invalid cutover owner grant scope".into());
        }
        Ok(plan)
    }

    fn owner(&self) -> OwnerScope<'_> {
        OwnerScope {
            principal: &self.owner_principal,
            device: &self.owner_device,
            generation: self.owner_generation,
            fingerprint: &self.owner_key_fingerprint,
        }
    }
}

/// Apply the approved scoped owner grant using the established runtime writer.
pub async fn grant_cutover_owner_project(
    path: &Path,
    pinned: &OsStr,
) -> Result<(), Box<dyn Error>> {
    let bytes = protected_plan(path, PLAN_PATH)?;
    let plan = Plan::parse(&bytes, pinned)?;
    let settings = settings::Settings::load()?;
    if settings.server_id != Some(plan.server_id)
        || settings.store_incarnation != Some(plan.incarnation)
    {
        return Err("cutover owner grant settings do not match plan".into());
    }
    let pool = dependencies::database(&settings).await?;
    let outcome = apply(&pool, &plan).await?;
    let receipt = serde_json::json!({
        "outcome": outcome,
        "server_id": plan.server_id,
        "incarnation": plan.incarnation,
        "owner_device": plan.owner_device,
        "owner_generation": plan.owner_generation,
        "owner_key_fingerprint": plan.owner_key_fingerprint,
        "project_id": plan.project_id,
        "approved_evidence": plan.approved_evidence,
    });
    let mut output = std::io::stdout().lock();
    writeln!(output, "{receipt}")?;
    Ok(output.flush()?)
}

fn protected_plan(path: &Path, expected: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    if path != Path::new(expected) || path.canonicalize().ok().as_deref() != Some(path) {
        return Err("owner grant requires its fixed root-owned plan mount".into());
    }
    settings::read_protected_file(path, PLAN_LIMIT)
        .ok_or_else(|| "could not read protected owner grant plan".into())
}

async fn apply(pool: &PgPool, plan: &Plan) -> Result<&'static str, Box<dyn Error>> {
    let mut tx = checklist_store_core::begin_exclusive(pool)
        .await
        .map_err(|_| "could not obtain bounded exclusive cutover admission")?;
    sqlx::query("SET LOCAL synchronous_commit = on")
        .execute(&mut *tx)
        .await
        .map_err(|_| "could not require durable cutover owner grant")?;
    let outcome = grant(&mut tx, plan).await?;
    tx.commit()
        .await
        .map_err(|_| "could not commit cutover owner grant")?;
    Ok(outcome)
}

async fn grant(db: &mut PgConnection, plan: &Plan) -> Result<&'static str, Box<dyn Error>> {
    let (semantic, external) =
        sqlx::query_as::<_, (bool, bool)>(include_str!("cutover_owner_grant/boundary.sql"))
            .bind(plan.server_id)
            .bind(plan.incarnation)
            .bind(plan.approved_evidence.as_bytes())
            .fetch_optional(&mut *db)
            .await
            .map_err(|_| "could not lock cutover owner grant boundary")?
            .ok_or("cutover owner grant boundary does not match plan")?;
    lock_owner_project(db, &plan.owner(), &plan.project_id).await?;
    let prior = sqlx::query_scalar::<_, bool>(include_str!("cutover_owner_grant/prior.sql"))
        .bind(&plan.project_id)
        .bind(&plan.owner_device)
        .bind(plan.owner_generation)
        .fetch_optional(&mut *db)
        .await
        .map_err(|_| "could not read exact cutover owner grant")?;
    match (prior, semantic, external) {
        (Some(true), true, _) => Ok("already_granted"),
        (None, false, false) => insert_grant(db, plan).await,
        _ => Err("cutover owner grant refused by prior scope or write state".into()),
    }
}

async fn lock_owner_project(
    db: &mut PgConnection,
    owner: &OwnerScope<'_>,
    project_id: &str,
) -> Result<bool, Box<dyn Error>> {
    sqlx::query_scalar::<_, bool>(include_str!("cutover_owner_grant/scope.sql"))
        .bind(owner.principal)
        .bind(owner.device)
        .bind(owner.generation)
        .bind(project_id)
        .bind(owner.fingerprint.as_bytes())
        .fetch_optional(db)
        .await
        .map_err(|_| "could not lock current owner and approved project")?
        .ok_or_else(|| "current owner or project does not match plan".into())
}

async fn insert_owner_grant(
    db: &mut PgConnection,
    project_id: &str,
    owner: &OwnerScope<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         VALUES ($1,$2,$3,'{}')",
    )
    .bind(project_id)
    .bind(owner.device)
    .bind(owner.generation)
    .execute(db)
    .await?;
    Ok(())
}

async fn insert_grant(db: &mut PgConnection, plan: &Plan) -> Result<&'static str, Box<dyn Error>> {
    insert_owner_grant(db, &plan.project_id, &plan.owner())
        .await
        .map_err(|_| "could not write selected cutover owner grant")?;
    checklist_store_core::mark_semantic(db)
        .await
        .map_err(|_| "could not mark cutover owner grant as semantic")?;
    Ok("granted")
}

pub(super) mod running;

#[cfg(test)]
mod tests;
