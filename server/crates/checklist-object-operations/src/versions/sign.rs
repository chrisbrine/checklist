use super::{Authority, Error, GRANT_SECONDS, Grant, Objects, timestamp};
use crate::backend::{self, BrowserScope, SignedTransfer, Transfer};
use sqlx::PgConnection;
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

impl Objects {
    /// Sign a transfer after its authority, object and reservation are locked.
    pub async fn sign(
        &self,
        db: &mut PgConnection,
        grant: Grant<'_>,
    ) -> Result<Option<(SignedTransfer, String)>, Error> {
        Ok(self
            .sign_bound(db, grant, None)
            .await?
            .map(|(_, transfer, expires)| (transfer, expires)))
    }

    pub async fn sign_bound(
        &self,
        db: &mut PgConnection,
        grant: Grant<'_>,
        browser: Option<BrowserScope>,
    ) -> Result<Option<(Uuid, SignedTransfer, String)>, Error> {
        let id = Uuid::new_v4();
        let now: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *db)
            .await?;
        let seconds = (grant.latest - now).whole_seconds().min(GRANT_SECONDS);
        if seconds < 1 {
            return Ok(None);
        }
        let mut signed = self
            .require_signer()?
            .sign(
                id,
                grant.authority.epoch,
                grant.locator,
                grant.transfer,
                Duration::from_secs(seconds as u64),
            )
            .await?;
        if !grant.issuer.owner && browser.is_none() {
            // object_authority holds the broker attestation row FOR SHARE until
            // this transaction ends. The role used for authorization therefore
            // cannot change before it is bound into this transfer grant.
            signed.binding.agent_scope = Some(backend::AgentScope {
                role: grant.issuer.role(db).await?.into(),
                capability: grant.issuer.capability.into(),
            });
        }
        signed.binding.browser_scope = browser;
        let expires = now + time::Duration::seconds(seconds);
        let (method, from, to) = match grant.transfer {
            Transfer::Get { range } => (
                "GET",
                range.map(|r| r.start() as i64),
                range.map(|r| r.end() as i64),
            ),
            Transfer::Put { .. } => ("PUT", None, None),
        };
        let binding = serde_json::to_value(&signed.binding).expect("serializable grant binding");
        let scope = grant_scope(
            grant.authority,
            grant.issuer.id,
            grant.object,
            (method, from, to),
        );
        sqlx::query(
            "INSERT INTO checklist.transfer_grants
             (id,object_id,method,source_scope,generation,locator,expected_bytes,range_from,range_to,
              hold_id,upload_id,created_at,expires_at,issuer_id,issuer_generation)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)",
        )
        .bind(id).bind(grant.object).bind(method).bind(scope.as_ref())
        .bind(grant.authority.grant_generation).bind(binding).bind(grant.bytes as i64)
        .bind(from).bind(to).bind(grant.hold).bind(grant.upload)
        .bind(now).bind(expires).bind(grant.issuer.id).bind(grant.authority.issuer_generation)
        .execute(db).await?;
        Ok(Some((id, signed, timestamp(expires))))
    }
}

fn grant_scope(
    authority: &Authority,
    issuer: &str,
    object: Uuid,
    range: (&str, Option<i64>, Option<i64>),
) -> ring::digest::Digest {
    let (method, from, to) = range;
    ring::digest::digest(
        &ring::digest::SHA256,
        &serde_json::to_vec(&(
            authority.incarnation,
            authority.epoch,
            issuer,
            authority.issuer_generation,
            authority.grant_generation,
            object,
            method,
            from,
            to,
        ))
        .expect("serializable scope"),
    )
}
