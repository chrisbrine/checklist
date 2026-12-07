use super::{Destination, Digest, Error, Importer, Result, Signed, canonical, digest, hex};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityLink {
    pub destination: Destination,
    pub source_snapshot: Digest,
    pub source_incarnation: Uuid,
    pub legacy_principal: String,
    pub verified_principal: String,
    pub expires_at: String,
    pub issuer: LinkIssuer,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LinkIssuer {
    Owner { device: String, generation: i64 },
    Worker(WorkerLineage),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerLineage {
    pub machine: String,
    pub machine_generation: i64,
    pub project: String,
    pub workspace: String,
    pub session: String,
    pub prior_authorization_generation: i64,
    pub authorization_generation: i64,
    pub provider: String,
    pub native_installation: String,
    pub conversation: String,
    pub subagent: Option<String>,
    pub project_grant_generation: i64,
}

impl Importer {
    /// The continuity verifier attests exact legacy evidence. The second
    /// signature must be from today's owner device or trusted machine.
    pub async fn link_identity(
        &self,
        continuity_key: &[u8],
        signed: &Signed<IdentityLink>,
        present_authority_signature: &[u8],
    ) -> Result<()> {
        signed.verify("legacy-identity-continuity", continuity_key)?;
        let link = &signed.statement;
        if link.destination != self.destination
            || link.source_snapshot != self.bundle.snapshot
            || link.source_incarnation != self.bundle.incarnation
            || link.legacy_principal.is_empty()
            || link.legacy_principal.contains('\0')
            || link.verified_principal.is_empty()
            || link.verified_principal.contains('\0')
        {
            return Err(Error::Unproved(
                "exact identity and source snapshot lineage",
            ));
        }
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        if !matches!(mode.as_str(), "read_only" | "writable") {
            return Err(Error::Fenced);
        }
        let (kind, key) = self.authority_key(&mut tx, link).await?;
        if key == continuity_key {
            return Err(Error::Unproved(
                "independent continuity and present authority keys",
            ));
        }
        super::proof::verify(
            &key,
            &Signed::message("legacy-identity-acceptance", link)?,
            present_authority_signature,
        )?;
        // Signature encoding is not an identity. A freshly signed retry of
        // the identical statement has the same proof reference.
        let proof = hex(&digest(&canonical(link)?));
        let existing: Option<(String, String, String)> = sqlx::query_as(
            "SELECT verified_principal::text,binding_kind,proof_ref::text
             FROM checklist.legacy_principal_bindings WHERE source_snapshot_id=$1 AND legacy_principal=$2 FOR UPDATE",
        ).bind(&self.bundle.snapshot[..]).bind(&link.legacy_principal)
            .fetch_optional(&mut *tx).await?;
        if let Some((principal, binding, original)) = existing {
            if (principal.as_str(), binding.as_str(), original.as_str())
                != (link.verified_principal.as_str(), kind, proof.as_str())
            {
                return Err(Error::Conflict(
                    "legacy principal already has a different link",
                ));
            }
            tx.commit().await?;
            return Ok(());
        }
        self.insert_link(&mut tx, link, kind, proof).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn authority_key(
        &self,
        db: &mut PgConnection,
        link: &IdentityLink,
    ) -> Result<(&'static str, Vec<u8>)> {
        match &link.issuer {
            LinkIssuer::Owner { device, generation } => {
                let (owner, key) = super::proof::owner_key(&mut *db, device, *generation).await?;
                if owner != link.verified_principal {
                    return Err(Error::Unproved("stable owner principal"));
                }
                Ok(("owner", key))
            }
            LinkIssuer::Worker(worker) => {
                let key = self.worker_key(&mut *db, link, worker).await?;
                Ok(("worker", key))
            }
        }
    }

    async fn insert_link(
        &self,
        db: &mut PgConnection,
        link: &IdentityLink,
        kind: &str,
        proof: String,
    ) -> Result<()> {
        super::proof::require_fresh(&mut *db, &link.expires_at).await?;
        let scope = match &link.issuer {
            LinkIssuer::Owner { .. } => None,
            LinkIssuer::Worker(worker) => Some(worker.project.as_str()),
        };
        let reserved: (bool, bool) =
            sqlx::query_as(include_str!("statements/insert_link_select_commands.sql"))
                .bind(&link.legacy_principal)
                .bind(scope)
                .fetch_one(&mut *db)
                .await?;
        if !reserved.0 || reserved.1 {
            return Err(Error::Unproved(
                "legacy command namespace and exact grant scope",
            ));
        }
        let overlap: bool = sqlx::query_scalar(include_str!(
            "statements/insert_link_select_legacy_principal_bindings.sql"
        ))
        .bind(&self.bundle.snapshot[..])
        .bind(&link.legacy_principal)
        .bind(&link.verified_principal)
        .fetch_one(&mut *db)
        .await?;
        if overlap {
            return Err(Error::Conflict(
                "overlapping legacy alias receipts require reconciliation",
            ));
        }
        sqlx::query(include_str!(
            "statements/insert_link_insert_legacy_principal_bindings.sql"
        ))
        .bind(&self.bundle.snapshot[..])
        .bind(&link.legacy_principal)
        .bind(&link.verified_principal)
        .bind(kind)
        .bind(proof)
        .execute(&mut *db)
        .await?;
        Ok(())
    }

    async fn worker_key(
        &self,
        db: &mut PgConnection,
        link: &IdentityLink,
        worker: &WorkerLineage,
    ) -> Result<Vec<u8>> {
        check_historical_worker(db, link, worker).await?;
        let native_key = hex(&digest(&canonical(&[
            &worker.native_installation,
            &worker.conversation,
        ])?));
        let key: Option<Vec<u8>> =
            sqlx::query_scalar(include_str!("statements/worker_key_select_sessions.sql"))
                .bind(&worker.session)
                .bind(&link.verified_principal)
                .bind(worker.authorization_generation)
                .bind(&worker.project)
                .bind(&worker.workspace)
                .bind(&worker.machine)
                .bind(worker.machine_generation)
                .bind(&worker.provider)
                .bind(&worker.native_installation)
                .bind(&worker.conversation)
                .bind(worker.subagent.as_deref())
                .bind(worker.prior_authorization_generation)
                .bind(native_key)
                .bind(worker.project_grant_generation)
                .fetch_optional(db)
                .await?;
        key.ok_or(Error::Unproved(
            "current host attestation, canonical session and grant",
        ))
    }
}

async fn check_historical_worker(
    db: &mut PgConnection,
    link: &IdentityLink,
    worker: &WorkerLineage,
) -> Result<()> {
    use super::bundle::Line;
    if worker.authorization_generation <= worker.prior_authorization_generation
        || worker.prior_authorization_generation < 1
    {
        return Err(Error::Unproved("fresh authorization generation"));
    }
    let historical: Vec<u8> = sqlx::query_scalar(
        "SELECT line FROM checklist.move_import_rows
             WHERE part='records/records--session.ndjson' AND identity=$1",
    )
    .bind(canonical(&("records", [&worker.session]))?)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Unproved("historical native session"))?;
    let original: Line = super::parse(&historical)?;
    let details = &original.body["data"];
    let enrolled = details["project_ids"]
        .as_array()
        .is_some_and(|projects| projects.iter().any(|project| project == &worker.project))
        || original.body["project_id"] == worker.project;
    if !enrolled
        || details["provider"] != worker.provider
        || details["installation"] != worker.native_installation
        || details["native_conversation_id"] != worker.conversation
        || details["native_subagent_id"].as_str() != worker.subagent.as_deref()
        || details["principal"].as_str().unwrap_or(&worker.session) != link.legacy_principal
    {
        return Err(Error::Unproved(
            "same native installation, provider, conversation, principal and scope",
        ));
    }
    Ok(())
}
