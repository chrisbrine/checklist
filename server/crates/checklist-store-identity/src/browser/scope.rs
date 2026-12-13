use crate::pairing::{live_issuer, revoke_keys_and_families};
use crate::{CredentialsStore, OperatorAuthority, json};
use checklist_domain::identity::{
    Audience, BROWSER_PROJECT_LIMIT, BrowserCapability, browser_capabilities_valid,
    browser_issuer_valid, identifier_valid,
};
use checklist_store_core::{Error, Lane};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};
use std::collections::BTreeSet;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserGrant {
    pub project_id: String,
    pub capabilities: Vec<BrowserCapability>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserGrantChange {
    pub project_id: String,
    pub capabilities: Vec<BrowserCapability>,
    #[serde(deserialize_with = "explicit_generation")]
    pub expected_generation: Option<i64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserScopeChange {
    pub issuer_id: String,
    pub expected_issuer_generation: i64,
    pub projects: Vec<BrowserGrantChange>,
    pub reason: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserRevoke {
    pub issuer_id: String,
    pub expected_issuer_generation: i64,
    pub grant: Option<BrowserGrantRevocation>,
    pub reason: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserGrantRevocation {
    pub project_id: String,
    pub expected_generation: i64,
}

fn explicit_generation<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<i64>, D::Error> {
    Option::<i64>::deserialize(input)
}

pub(crate) fn check_reason(reason: &str) -> Result<(), Error> {
    if reason.trim().is_empty() || reason.len() > 512 || reason.chars().any(char::is_control) {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

pub(super) fn sort_grants(grants: &mut [BrowserGrant]) -> Result<(), Error> {
    let ids = grants.iter().map(|grant| grant.project_id.as_str());
    check_project_ids(ids)?;
    for grant in &mut *grants {
        if !browser_capabilities_valid(&grant.capabilities) {
            return Err(Error::InvalidInput);
        }
        grant.capabilities.sort_unstable();
    }
    grants.sort_unstable_by(|a, b| a.project_id.cmp(&b.project_id));
    Ok(())
}

fn check_project_ids<'a>(ids: impl Iterator<Item = &'a str>) -> Result<(), Error> {
    let mut unique = BTreeSet::new();
    for id in ids {
        if !identifier_valid(id) || !unique.insert(id) || unique.len() > BROWSER_PROJECT_LIMIT {
            return Err(Error::InvalidInput);
        }
    }
    if unique.is_empty() {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

pub(super) async fn check_projects<'a>(
    db: &mut PgConnection,
    ids: impl Iterator<Item = &'a str>,
) -> Result<(), Error> {
    let projects: Vec<_> = ids.collect();
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.projects WHERE id::text=ANY($1) AND NOT archived
         ORDER BY id FOR SHARE",
    )
    .bind(&projects)
    .fetch_all(db)
    .await?;
    if found.len() != projects.len() {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

pub(super) async fn apply_grant(
    db: &mut PgConnection,
    issuer: &str,
    grant: &BrowserGrant,
    generation: i64,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.project_grants (project_id,issuer_id,generation,workspace_id,capabilities)
         VALUES ($1,$2,$3,NULL,$4)
         ON CONFLICT (project_id,issuer_id) DO UPDATE SET generation=EXCLUDED.generation,
            workspace_id=NULL,capabilities=EXCLUDED.capabilities,revoked_at=NULL",
    )
    .bind(&grant.project_id)
    .bind(issuer)
    .bind(generation)
    .bind(json(&grant.capabilities)?)
    .execute(db)
    .await?;
    Ok(())
}

/// A paired reader gets every capability on every live project up to the web
/// bound, oldest first, and on every archived one (owner direction, 13 December 2026).
pub(super) async fn grant_all_projects(db: &mut PgConnection, issuer: &str) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.project_grants (project_id,issuer_id,generation,workspace_id,capabilities)
         SELECT p.id,$1,1,NULL,$2 FROM checklist.projects p WHERE p.archived OR p.id IN
           (SELECT id FROM checklist.projects WHERE NOT archived ORDER BY created_at,id LIMIT $3)
         ORDER BY p.id ON CONFLICT (project_id,issuer_id) DO NOTHING",
    )
    .bind(issuer)
    .bind(json(&BrowserCapability::ALL)?)
    .bind(BROWSER_PROJECT_LIMIT as i64)
    .execute(db)
    .await?;
    Ok(())
}

impl CredentialsStore {
    /// The runtime commits this transaction together with its operator audit event.
    pub async fn prepare_browser_reader_scope(
        &self,
        operator: &OperatorAuthority,
        request: &BrowserScopeChange,
    ) -> Result<(Transaction<'static, Postgres>, Value), Error> {
        self.require_operator(operator)?;
        check_reason(&request.reason)?;
        let mut grants: Vec<_> = request
            .projects
            .iter()
            .map(|change| BrowserGrant {
                project_id: change.project_id.clone(),
                capabilities: change.capabilities.clone(),
            })
            .collect();
        sort_grants(&mut grants)?;
        let (mut tx, _) = self.primary.begin(Lane::Write).await?;
        lock_reader(
            &mut tx,
            &request.issuer_id,
            request.expected_issuer_generation,
        )
        .await?;
        check_projects(
            &mut tx,
            grants.iter().map(|grant| grant.project_id.as_str()),
        )
        .await?;
        let mut changed = Vec::with_capacity(grants.len());
        for grant in grants {
            let expected = request
                .projects
                .iter()
                .find(|change| change.project_id == grant.project_id)
                .and_then(|change| change.expected_generation);
            let generation = replace_grant(&mut tx, &request.issuer_id, &grant, expected).await?;
            changed.push(serde_json::json!({
                "project_id":grant.project_id, "capabilities":grant.capabilities,
                "generation":generation,
            }));
        }
        limit_project_count(&mut tx, &request.issuer_id).await?;
        checklist_store_core::mark_semantic(&mut tx).await?;
        Ok((tx, json(&changed)?))
    }

    /// The runtime commits this transaction together with its operator audit event.
    pub async fn prepare_browser_reader_revoke(
        &self,
        operator: &OperatorAuthority,
        request: &BrowserRevoke,
    ) -> Result<(Transaction<'static, Postgres>, i64), Error> {
        self.require_operator(operator)?;
        check_reason(&request.reason)?;
        let (mut tx, _) = self.primary.begin(Lane::Write).await?;
        let id = &request.issuer_id;
        lock_reader(&mut tx, id, request.expected_issuer_generation).await?;
        let generation = match &request.grant {
            Some(grant) => revoke_grant(&mut tx, id, grant).await?,
            None => revoke_issuer(&mut tx, id, request.expected_issuer_generation).await?,
        };
        checklist_store_core::mark_semantic(&mut tx).await?;
        Ok((tx, generation))
    }
}

async fn replace_grant(
    db: &mut PgConnection,
    issuer: &str,
    grant: &BrowserGrant,
    expected: Option<i64>,
) -> Result<i64, Error> {
    let current = grant_generation(db, issuer, &grant.project_id).await?;
    if current != expected {
        return Err(Error::Conflict);
    }
    let generation = successor(current.unwrap_or(0))?;
    apply_grant(db, issuer, grant, generation).await?;
    Ok(generation)
}

async fn lock_reader(db: &mut PgConnection, id: &str, expected: i64) -> Result<(), Error> {
    if !browser_issuer_valid(id) || expected < 1 {
        return Err(Error::InvalidInput);
    }
    let issuer = live_issuer(db, id, true).await?;
    if issuer.kind != Audience::Browser.issuer_kind() {
        return Err(Error::Unauthorized);
    }
    if issuer.generation != expected {
        return Err(Error::Conflict);
    }
    Ok(())
}

async fn limit_project_count(db: &mut PgConnection, issuer: &str) -> Result<(), Error> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants g JOIN checklist.projects p ON p.id=g.project_id
         WHERE g.issuer_id=$1 AND g.revoked_at IS NULL AND NOT p.archived",
    )
    .bind(issuer)
    .fetch_one(db)
    .await?;
    (count <= BROWSER_PROJECT_LIMIT as i64)
        .then_some(())
        .ok_or(Error::InvalidInput)
}

async fn grant_generation(
    db: &mut PgConnection,
    id: &str,
    project: &str,
) -> Result<Option<i64>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT generation::bigint FROM checklist.project_grants WHERE issuer_id=$1 AND project_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(project)
    .fetch_optional(db)
    .await?)
}

fn successor(generation: i64) -> Result<i64, Error> {
    generation.checked_add(1).ok_or(Error::Conflict)
}

async fn revoke_grant(
    db: &mut PgConnection,
    id: &str,
    grant: &BrowserGrantRevocation,
) -> Result<i64, Error> {
    if !identifier_valid(&grant.project_id) || grant.expected_generation < 1 {
        return Err(Error::InvalidInput);
    }
    let generation = successor(grant.expected_generation)?;
    let updated = sqlx::query(
        "UPDATE checklist.project_grants SET generation=$4,revoked_at=clock_timestamp()
         WHERE issuer_id=$1 AND project_id=$2 AND generation=$3 AND revoked_at IS NULL",
    )
    .bind(id)
    .bind(&grant.project_id)
    .bind(grant.expected_generation)
    .bind(generation)
    .execute(db)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(generation)
}

async fn revoke_issuer(db: &mut PgConnection, id: &str, prior: i64) -> Result<i64, Error> {
    let generation = successor(prior)?;
    sqlx::query(
        "UPDATE checklist.issuer_bindings SET generation=$2,revoked_at=clock_timestamp() WHERE id=$1",
    )
    .bind(id)
    .bind(generation)
    .execute(&mut *db)
    .await?;
    revoke_keys_and_families(db, id).await?;
    Ok(generation)
}
