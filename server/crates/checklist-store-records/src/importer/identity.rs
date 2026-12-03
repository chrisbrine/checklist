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
        let reserved: (bool, bool) = sqlx::query_as(
            "SELECT EXISTS (SELECT FROM checklist.commands WHERE principal=$1 AND receipt_kind='command'
                   AND legacy_digest IS NOT NULL),
                EXISTS (SELECT FROM checklist.commands WHERE principal=$1 AND receipt_kind='command'
                   AND ($2::text IS NOT NULL AND project_id::text IS DISTINCT FROM $2))",
        ).bind(&link.legacy_principal).bind(scope).fetch_one(&mut *db).await?;
        if !reserved.0 || reserved.1 {
            return Err(Error::Unproved(
                "legacy command namespace and exact grant scope",
            ));
        }
        let overlap: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT FROM checklist.legacy_principal_bindings b
                JOIN checklist.commands prior ON prior.principal=b.legacy_principal
                JOIN checklist.commands candidate ON candidate.principal=$2
                   AND prior.command_id=candidate.command_id
                   AND prior.project_id IS NOT DISTINCT FROM candidate.project_id
                WHERE b.source_snapshot_id=$1 AND b.verified_principal=$3
                   AND prior.receipt_kind='command' AND candidate.receipt_kind='command'
                   AND prior.legacy_digest IS NOT NULL AND candidate.legacy_digest IS NOT NULL
             )",
        )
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
        sqlx::query(
            "INSERT INTO checklist.legacy_principal_bindings
                (source_snapshot_id,legacy_principal,verified_principal,binding_kind,proof_ref)
             VALUES ($1,$2,$3,$4,$5)",
        )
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
        let key: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT ik.public_key FROM checklist.sessions s
             JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
             JOIN checklist.issuer_bindings m ON m.id=s.machine_id AND m.kind='machine'
             JOIN checklist.issuer_keys ik ON ik.issuer_id=m.id AND ik.generation=m.generation
             JOIN checklist.identity_machines host ON host.issuer_id=m.id AND host.providers ? s.provider
             JOIN checklist.project_grants g ON g.issuer_id=s.id
             JOIN checklist.workspace_grants w ON w.id=g.workspace_id AND w.project_id=g.project_id AND w.machine_id=m.id
             JOIN checklist.session_projects sp ON sp.session_id=s.id AND sp.project_id=g.project_id
             JOIN checklist.native_conversations n ON n.session_id=s.id AND n.provider=s.provider
                AND n.native_conversation_id=$13 AND n.issuer_lineage_id=m.id
                AND n.native_subagent_id IS NOT DISTINCT FROM s.native_subagent_id
             JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
                AND b.workspace_id=w.id AND b.workspace_revision=w.revision AND b.machine_generation=m.generation
             JOIN checklist.project_grants mg ON mg.project_id=g.project_id AND mg.issuer_id=m.id
                AND (mg.workspace_id IS NULL OR mg.workspace_id=w.id)
                AND mg.generation=b.machine_grant_generation AND mg.revoked_at IS NULL
                AND b.attestation->>'root_ref'=w.root_ref
                AND b.attestation->>'root_fingerprint'=encode(w.root_fingerprint,'hex')
                AND b.attestation->>'binding_scope'=w.binding_scope
             WHERE s.id=$1 AND s.principal=$2 AND i.principal=s.principal AND s.state='active'
               AND s.authorization_generation=$3 AND i.generation=$3
               AND (s.details->>'legacy_authorization_frontier')::bigint=$12
               AND g.project_id=$4 AND w.id=$5 AND sp.workspace_id=w.id AND sp.status='active'
               AND g.generation=$14 AND sp.generation=$14
               AND m.id=$6 AND m.generation=$7 AND s.provider=$8 AND s.native_installation=$9
               AND s.native_conversation_id=$10 AND s.native_subagent_id IS NOT DISTINCT FROM $11
               AND i.revoked_at IS NULL AND m.revoked_at IS NULL AND g.revoked_at IS NULL AND w.revoked_at IS NULL
               AND ik.purpose='machine_attestation' AND ik.revoked_at IS NULL
             FOR SHARE OF s,i,m,ik,host,g,w,sp,n,b,mg",
        ).bind(&worker.session).bind(&link.verified_principal).bind(worker.authorization_generation)
            .bind(&worker.project).bind(&worker.workspace).bind(&worker.machine).bind(worker.machine_generation)
            .bind(&worker.provider).bind(&worker.native_installation).bind(&worker.conversation)
            .bind(worker.subagent.as_deref()).bind(worker.prior_authorization_generation)
            .bind(native_key).bind(worker.project_grant_generation).fetch_optional(db).await?;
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
