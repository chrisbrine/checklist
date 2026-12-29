use super::{Error, Grant};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

// Use the admitted binding to avoid rediscovering the issuer and project on each
// write. The dependent CTEs keep the authority, object, admission and upload
// locks in acquisition order. No row lock can outlive the write transaction.
const LOCK_UPLOAD: &str = "
WITH authority AS MATERIALIZED (
    SELECT a.principal, a.issuer_generation, a.grant_generation
    FROM checklist.object_authority($1,$2,$3,$4,$5,true) a
    JOIN checklist.installation i ON i.singleton AND i.server_id=$6
    WHERE a.principal=$7 AND a.issuer_generation=$8 AND a.grant_generation=$9
      AND a.epoch=$10 AND a.incarnation=$11
), binding AS MATERIALIZED (
    SELECT a.principal, a.grant_generation
    FROM authority a
    JOIN checklist.transfer_grants g ON g.id=$12 AND g.issuer_id=$1
    JOIN checklist.objects o ON o.id=g.object_id
    WHERE g.issuer_generation=a.issuer_generation AND g.generation=a.grant_generation
      AND g.method='PUT' AND g.locator=$13 AND g.expected_bytes=$14
      AND g.source_scope=$15 AND g.upload_id=$16 AND g.hold_id IS NULL
      AND g.range_from IS NULL AND g.range_to IS NULL
      AND o.id=$17 AND o.bucket_role='managed' AND o.state='reserved' AND o.project_id=$2
      AND o.bucket=$18 AND o.sha256=$19 AND o.size=$14 AND o.provider_version IS NULL
    FOR SHARE OF g,o
), active AS MATERIALIZED (
    SELECT b.principal, b.grant_generation, a.deadline
    FROM binding b JOIN checklist.transfer_admissions a ON a.id=$20 AND a.grant_id=$12
    WHERE a.finished_at IS NULL AND a.edge_ended_at IS NULL AND a.proxy_ended_at IS NULL
      AND a.deadline > clock_timestamp()
    FOR SHARE OF a
)
SELECT set_config('synchronous_commit','off',true)
FROM active a JOIN checklist.uploads u ON u.id=$16 AND u.object_id=$17
WHERE u.principal=a.principal AND u.grant_generation=a.grant_generation
  AND u.staging_key=$21 AND u.expires_at >= a.deadline AND u.state='reserved'
  AND u.staging_version IS NULL
FOR SHARE OF u";

impl Grant {
    pub(in crate::transfer_edge::db) async fn lock_upload(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        server_id: Uuid,
        incarnation: Uuid,
        admission: Uuid,
    ) -> Result<(), Error> {
        let kind = if self.binding.agent_scope.is_some() {
            super::IssuerKind::Agent
        } else {
            super::IssuerKind::Owner
        };
        let (role, capability) =
            self.managed_role(kind, self.project.as_deref().ok_or(Error::Forbidden)?)?;
        let locator = &self.binding.locator;
        // This transaction holds locks and changes no durable state. Its commit
        // releases the fence without waiting to flush PostgreSQL row-lock WAL.
        sqlx::query_scalar::<_, String>(LOCK_UPLOAD)
            .bind(&self.issuer)
            .bind(&self.project)
            .bind(self.binding.agent_scope.is_none())
            .bind(role)
            .bind(capability)
            .bind(server_id)
            .bind(&self.principal)
            .bind(self.issuer_generation)
            .bind(self.generation)
            .bind(self.binding.authority_epoch)
            .bind(incarnation)
            .bind(self.id)
            .bind(&self.binding_record)
            .bind(i64::try_from(self.bytes).map_err(|_| Error::Forbidden)?)
            .bind(self.scope.as_slice())
            .bind(self.upload)
            .bind(self.object_id)
            .bind(locator.bucket())
            .bind(self.sha256.as_slice())
            .bind(admission)
            .bind(locator.key())
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Forbidden)?;
        Ok(())
    }
}
