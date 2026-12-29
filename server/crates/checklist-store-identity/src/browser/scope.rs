use crate::pairing::{live_issuer, revoke_keys_and_families};
use crate::{CredentialsStore, OperatorAuthority};
use checklist_domain::identity::{Audience, BrowserCapability, browser_issuer_valid};
use checklist_store_core::{Error, Lane};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Postgres, Transaction};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserGrant {
    pub project_id: String,
    pub capabilities: Vec<BrowserCapability>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserRevoke {
    pub issuer_id: String,
    pub expected_issuer_generation: i64,
    pub reason: String,
}

pub(crate) fn check_reason(reason: &str) -> Result<(), Error> {
    if reason.trim().is_empty() || reason.len() > 512 || reason.chars().any(char::is_control) {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

impl CredentialsStore {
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
        let generation = revoke_issuer(&mut tx, id, request.expected_issuer_generation).await?;
        checklist_store_core::mark_semantic(&mut tx).await?;
        Ok((tx, generation))
    }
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

fn successor(generation: i64) -> Result<i64, Error> {
    generation.checked_add(1).ok_or(Error::Conflict)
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
