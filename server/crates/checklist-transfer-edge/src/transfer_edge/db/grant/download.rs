use super::{Error, Grant, IssuerKind};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

// Use the admitted binding to avoid rediscovering the issuer, project, grant
// and object on every 256 KiB download fence. The dependent MATERIALIZED CTEs
// keep authority -> grant/object -> admission -> hold -> icon-ref lock order.
macro_rules! managed_read_sql {
    ($authority_call:literal) => {
        concat!(
            "WITH authority AS MATERIALIZED (
    SELECT a.principal, a.issuer_generation, a.grant_generation
    FROM ",
            $authority_call,
            " a
    JOIN checklist.installation i ON i.singleton AND i.server_id=$6
    WHERE a.principal=$7 AND a.issuer_generation=$8 AND a.grant_generation=$9
      AND a.epoch=$10 AND a.incarnation=$11
), binding AS MATERIALIZED (
    SELECT a.principal, o.id AS object_id, o.project_id, o.kind AS object_kind,
           o.ticket_id, o.object_version, o.sha256
    FROM authority a
    JOIN checklist.transfer_grants g ON g.id=$12 AND g.issuer_id=$1
    JOIN checklist.objects o ON o.id=g.object_id
    WHERE g.issuer_generation=a.issuer_generation AND g.generation=a.grant_generation
      AND g.method='GET' AND g.locator=$13 AND g.expected_bytes=$14
      AND g.source_scope=$15 AND g.upload_id IS NULL AND g.hold_id=$16
      AND g.range_from IS NOT DISTINCT FROM $17 AND g.range_to IS NOT DISTINCT FROM $18
      AND o.id=$19 AND o.object_version=$20 AND o.bucket_role='managed'
      AND o.state='available' AND o.project_id=$2
      AND o.bucket=$21 AND o.object_key=$22 AND o.sha256=$23
      AND o.size=$24 AND o.provider_version IS NULL
      AND NOT EXISTS (
          SELECT 1 FROM checklist.object_removal_intents r
          WHERE r.object_id=o.id AND r.state='admitted'
      )
    FOR SHARE OF g,o
), active AS MATERIALIZED (
    SELECT b.principal, b.object_id, b.project_id, b.object_kind,
           b.ticket_id, b.object_version, b.sha256, a.deadline
    FROM binding b JOIN checklist.transfer_admissions a ON a.id=$25 AND a.grant_id=$12
    WHERE a.finished_at IS NULL AND a.edge_ended_at IS NULL AND a.proxy_ended_at IS NULL
      AND a.deadline > clock_timestamp()
    FOR SHARE OF a
), held AS MATERIALIZED (
    SELECT a.project_id, a.object_id, (h.kind='project_icon_reader') AS is_icon
    FROM active a JOIN checklist.storage_holds h ON h.id=$16 AND h.object_id=a.object_id
    WHERE h.project_id=a.project_id AND h.state='active' AND h.expires_at >= a.deadline
      AND (h.kind='project_icon_reader')=(a.object_kind='project_icon')
      AND (h.kind<>'project_icon_reader' OR (
           h.attachment_id IS NULL AND a.ticket_id IS NULL
           AND h.owner_reference_id=a.principal
           AND h.details->'object_version'=to_jsonb(a.object_version)
           AND h.details->>'sha256'=encode(a.sha256,'hex')))
    FOR SHARE OF h
), icon_ref AS MATERIALIZED (
    SELECT r.object_id
    FROM held h
    JOIN checklist.object_references r
      ON r.project_id=h.project_id AND r.ref_id=h.project_id
     AND r.object_id=h.object_id AND r.ticket_id IS NULL
     AND r.ref_kind='project' AND r.representation='icon' AND r.active
    WHERE h.is_icon
    FOR SHARE OF r
)
SELECT set_config('synchronous_commit','off',true)
FROM held h
WHERE NOT h.is_icon OR EXISTS (SELECT 1 FROM icon_ref)"
        )
    };
}

const LOCK_MANAGED_READ: &str =
    managed_read_sql!("checklist.object_authority($1,$2,$3,$4,$5,false)");
const LOCK_BROWSER_READ: &str =
    managed_read_sql!("checklist.object_authority($1,$2,$3,$4,$5,false,$12)");

const LOCK_PORTABLE_READ: &str = "
WITH fence AS MATERIALIZED (
    SELECT 1 WHERE pg_try_advisory_xact_lock_shared(4849322660381414401)
), installation AS MATERIALIZED (
    SELECT i.authority_epoch::bigint AS authority_epoch
    FROM fence
    JOIN checklist.installation i ON i.singleton
    WHERE i.server_id=$1 AND i.incarnation=$2 AND i.authority_epoch=$3
      AND i.admission_mode='writable' AND NOT pg_is_in_recovery()
      AND NOT EXISTS (SELECT 1 FROM checklist.promotion_boundary WHERE promoted_at IS NULL)
), issuer AS MATERIALIZED (
    SELECT ib.id, ib.principal, ib.generation, inst.authority_epoch
    FROM installation inst
    JOIN checklist.issuer_bindings ib ON ib.id=$4
    WHERE ib.principal=$5 AND ib.kind='owner_device'
      AND ib.generation=$6 AND ib.revoked_at IS NULL
    FOR SHARE OF ib
), portable AS MATERIALIZED (
    SELECT ib.id, ib.principal, ib.generation, ib.authority_epoch
    FROM issuer ib
    WHERE checklist.lock_portable_transfer($7,$2,ib.principal,ib.authority_epoch)
), binding AS MATERIALIZED (
    SELECT o.id AS object_id, o.kind AS object_kind
    FROM portable p
    JOIN checklist.transfer_grants g ON g.id=$7 AND g.issuer_id=p.id
    JOIN checklist.objects o ON o.id=g.object_id
    WHERE g.issuer_generation=p.generation AND g.generation=p.authority_epoch
      AND g.method='GET' AND g.locator=$8 AND g.expected_bytes=$9
      AND g.source_scope=$10 AND g.upload_id IS NULL AND g.hold_id=$11
      AND g.range_from IS NULL AND g.range_to IS NULL
      AND o.id=$12 AND o.object_version=$13 AND o.project_id IS NULL
      AND o.bucket_role='portable_export' AND o.state='available'
      AND o.bucket=$14 AND o.object_key=$15 AND o.sha256=$16
      AND o.size=$17 AND o.provider_version IS NULL
      AND NOT EXISTS (
          SELECT 1 FROM checklist.object_removal_intents r
          WHERE r.object_id=o.id AND r.state='admitted'
      )
    FOR SHARE OF g,o
), active AS MATERIALIZED (
    SELECT b.object_id, b.object_kind, a.deadline
    FROM binding b JOIN checklist.transfer_admissions a ON a.id=$18 AND a.grant_id=$7
    WHERE a.finished_at IS NULL AND a.edge_ended_at IS NULL AND a.proxy_ended_at IS NULL
      AND a.deadline > clock_timestamp()
    FOR SHARE OF a
)
SELECT set_config('synchronous_commit','off',true)
FROM active a JOIN checklist.storage_holds h ON h.id=$11 AND h.object_id=a.object_id
WHERE h.project_id IS NULL AND h.state='active' AND h.expires_at >= a.deadline
  AND h.kind<>'project_icon_reader' AND a.object_kind<>'project_icon'
FOR SHARE OF h";

impl Grant {
    pub(in crate::transfer_edge::db) async fn lock_read(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        server_id: Uuid,
        incarnation: Uuid,
        admission: Uuid,
    ) -> Result<(), Error> {
        if self.put
            || self.upload.is_some()
            || !self.valid_get_range(self.issuer_kind == IssuerKind::Owner)
        {
            return Err(Error::Forbidden);
        }
        let hold = self.hold.as_deref().ok_or(Error::Forbidden)?;
        match (&self.project, self.bucket_role.as_str(), self.issuer_kind) {
            (Some(project), "managed", _) => {
                self.lock_managed_read(tx, project, hold, (server_id, incarnation, admission))
                    .await
            }
            (None, "portable_export", IssuerKind::Owner)
                if self.binding.agent_scope.is_none()
                    && self.binding.browser_scope.is_none()
                    && self.generation == self.binding.authority_epoch
                    && self.range.is_none() =>
            {
                self.lock_portable_read(tx, hold, (server_id, incarnation, admission))
                    .await
            }
            _ => Err(Error::Forbidden),
        }
    }

    async fn lock_managed_read(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        project: &str,
        hold: &str,
        (server_id, incarnation, admission): (Uuid, Uuid, Uuid),
    ) -> Result<(), Error> {
        let (role, capability) = self.managed_role(self.issuer_kind, project)?;
        let expected_bytes = i64::try_from(self.bytes).map_err(|_| Error::Forbidden)?;
        let object_bytes = i64::try_from(self.object_bytes).map_err(|_| Error::Forbidden)?;
        let range_from = self
            .range
            .map(|r| i64::try_from(r.start()))
            .transpose()
            .map_err(|_| Error::Forbidden)?;
        let range_to = self
            .range
            .map(|r| i64::try_from(r.end()))
            .transpose()
            .map_err(|_| Error::Forbidden)?;
        let sql = match self.issuer_kind {
            IssuerKind::Browser => LOCK_BROWSER_READ,
            IssuerKind::Owner | IssuerKind::Agent => LOCK_MANAGED_READ,
        };
        // This transaction holds locks and changes no durable state. Its commit
        // releases the fence without waiting to flush PostgreSQL row-lock WAL.
        let query = self
            .bind_managed_authority(
                sqlx::query_scalar::<_, String>(sql),
                project,
                self.issuer_kind == IssuerKind::Owner,
                (role, capability),
                (server_id, incarnation),
            )
            .bind(expected_bytes)
            .bind(self.scope.as_slice())
            .bind(hold)
            .bind(range_from)
            .bind(range_to);
        self.exec_read_lock(query, tx, object_bytes, admission).await
    }

    async fn lock_portable_read(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        hold: &str,
        (server_id, incarnation, admission): (Uuid, Uuid, Uuid),
    ) -> Result<(), Error> {
        let expected_bytes = i64::try_from(self.bytes).map_err(|_| Error::Forbidden)?;
        let object_bytes = i64::try_from(self.object_bytes).map_err(|_| Error::Forbidden)?;
        let query = sqlx::query_scalar::<_, String>(LOCK_PORTABLE_READ)
            .bind(server_id)
            .bind(incarnation)
            .bind(self.binding.authority_epoch)
            .bind(&self.issuer)
            .bind(&self.principal)
            .bind(self.issuer_generation)
            .bind(self.id)
            .bind(&self.binding_record)
            .bind(expected_bytes)
            .bind(self.scope.as_slice())
            .bind(hold);
        self.exec_read_lock(query, tx, object_bytes, admission).await
    }

    async fn exec_read_lock<'a>(
        &'a self,
        query: sqlx::query::QueryScalar<'a, Postgres, String, sqlx::postgres::PgArguments>,
        tx: &mut Transaction<'_, Postgres>,
        object_bytes: i64,
        admission: Uuid,
    ) -> Result<(), Error> {
        let locator = &self.binding.locator;
        query
            .bind(self.object_id)
            .bind(self.object_version)
            .bind(locator.bucket())
            .bind(locator.key())
            .bind(self.sha256.as_slice())
            .bind(object_bytes)
            .bind(admission)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Forbidden)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "download_tests.rs"]
mod tests;
