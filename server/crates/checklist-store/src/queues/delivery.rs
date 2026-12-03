use super::{Lease, finish_lease, lock_lease, require_live_lease};
use crate::admission::{Access, Authorize, Caller, IssuerKind, Scope, check_caller};
use crate::base::{Error, Identity, Lane, Store, mark_external};
use crate::communication::{ReplyGrant, check_delivery_recipient};
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

/// Issued only after the effect intent and cutover marker commit. If a reply
/// is lost, recover this exact durable effect instead of sending again.
pub struct DeliveryPermit {
    identity: Identity,
    job_id: Uuid,
    lease_epoch: i64,
    intent_id: Uuid,
    recipient: String,
}

impl DeliveryPermit {
    pub fn intent_id(&self) -> Uuid {
        self.intent_id
    }

    pub fn recipient(&self) -> &str {
        &self.recipient
    }
}

pub enum DeliveryDisposition<'a> {
    Delivered { provider_effect_id: &'a str },
    DefinitivelyRefused,
}

#[derive(PartialEq, sqlx::FromRow)]
struct Delivery {
    session: String,
    invalidated: bool,
    generation: i64,
    external_outcome: String,
    recipient_grant: Option<Value>,
}

async fn load_delivery(
    db: &mut PgConnection,
    project: &str,
    target: &str,
    machine: &str,
    lock: bool,
) -> Result<Delivery, Error> {
    const SELECT: &str = "SELECT d.recipient_session_id::text AS session,
                  (s.ended_at IS NOT NULL OR s.authorization_generation <> d.recipient_generation) AS invalidated,
                  d.recipient_generation::bigint AS generation, d.external_outcome,
                  d.details->'recipient_grant' AS recipient_grant
           FROM checklist.deliveries d
           JOIN checklist.sessions s ON s.id = d.recipient_session_id
           WHERE d.project_id = $1 AND d.id = $2 AND s.machine_id = $3";
    let mut query = sqlx::QueryBuilder::new(SELECT);
    if lock {
        query.push(" FOR SHARE OF s FOR UPDATE OF d");
    }
    query
        .build_query_as()
        .bind(project)
        .bind(target)
        .bind(machine)
        .fetch_optional(db)
        .await?
        .ok_or(Error::LeaseLost)
}

impl Store {
    /// Recheck both grant bindings, the target generation and live lease
    /// before committing a durable external-effect intent.
    pub async fn admit_delivery(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<DeliveryPermit, Error> {
        let (project, machine) = delivery_authority(caller, scope)?;
        let (mut tx, installation) = self.begin(Lane::Write).await?;
        check_caller(&mut tx, installation.authority_epoch, caller, scope).await?;
        policy
            .authorize(&mut tx, caller, scope, Access::ExternalDelivery)
            .await?;
        let job = lock_lease(&mut tx, self.identity, lease).await?;
        if job.kind != "delivery"
            || job.project_id.as_deref() != Some(project)
            || job.machine_id.as_deref() != Some(machine)
        {
            return Err(Error::LeaseLost);
        }
        let observed = load_delivery(&mut tx, project, &job.target_id, machine, false).await?;
        if observed.invalidated || Some(observed.generation) != job.expected_target_generation {
            return Err(Error::LeaseLost);
        }
        // Lock recipient authority before the delivery row, as in message acknowledgment.
        let recipient_current = match (
            observed.external_outcome.as_str(),
            observed.recipient_grant.as_ref(),
        ) {
            ("never_dispatched" | "definitively_refused", Some(value)) => {
                let grant = ReplyGrant::deserialize(value).map_err(|_| Error::LeaseLost)?;
                check_delivery_recipient(
                    &mut tx,
                    project,
                    &observed.session,
                    observed.generation,
                    grant,
                )
                .await?
            }
            _ => false,
        };
        let delivery = load_delivery(&mut tx, project, &job.target_id, machine, true).await?;
        if delivery != observed {
            return Err(Error::LeaseLost);
        }
        match delivery.external_outcome.as_str() {
            "unknown" => return Err(Error::EffectRequiresReconciliation),
            "never_dispatched" | "definitively_refused" if recipient_current => {}
            "never_dispatched" | "definitively_refused" => return Err(Error::LeaseLost),
            _ => return Err(Error::Conflict),
        }
        let intent_id = Uuid::new_v4();
        sqlx::query!(
            "INSERT INTO checklist.delivery_effect_attempts
                 (project_id,delivery_id,ordinal,intent_id,job_id,lease_epoch,
                  recipient_generation,admitted_at,outcome)
             SELECT $1::text,$2::text,COALESCE(MAX(ordinal)+1,0),$3,$4,$5,$6,clock_timestamp(),'unknown'
             FROM checklist.delivery_effect_attempts WHERE project_id = $1 AND delivery_id = $2",
            project,
            job.target_id,
            intent_id,
            lease.id,
            lease.epoch,
            delivery.generation
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "UPDATE checklist.deliveries SET external_outcome = 'unknown'
             WHERE project_id = $1 AND id = $2",
            project,
            job.target_id
        )
        .execute(&mut *tx)
        .await?;
        mark_external(&mut tx).await?;
        // Check the deadline again at the end of the database-only admission.
        require_live_lease(&mut tx, lease).await?;
        tx.commit().await?;
        Ok(DeliveryPermit {
            identity: self.identity,
            job_id: lease.id,
            lease_epoch: lease.epoch,
            intent_id,
            recipient: delivery.session,
        })
    }

    /// Record evidence for the exact in-flight intent. A timed out or replaced
    /// lease needs the separate reconciliation path, never a second dispatch.
    pub async fn record_delivery_result(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        lease: &Lease,
        permit: DeliveryPermit,
        outcome: DeliveryDisposition<'_>,
        policy: &impl Authorize,
    ) -> Result<(), Error> {
        if (permit.identity, permit.job_id, permit.lease_epoch)
            != (self.identity, lease.id, lease.epoch)
        {
            return Err(Error::LeaseLost);
        }
        let (project, machine) = delivery_authority(caller, scope)?;
        let (mut tx, installation) = self.begin(Lane::Write).await?;
        check_caller(&mut tx, installation.authority_epoch, caller, scope).await?;
        policy
            .authorize(&mut tx, caller, scope, Access::ExternalDelivery)
            .await?;
        let job = lock_lease(&mut tx, self.identity, lease).await?;
        if job.kind != "delivery"
            || job.project_id.as_deref() != Some(project)
            || job.machine_id.as_deref() != Some(machine)
        {
            return Err(Error::LeaseLost);
        }
        let delivery = load_delivery(&mut tx, project, &job.target_id, machine, true).await?;
        if delivery.invalidated
            || delivery.session != permit.recipient
            || Some(delivery.generation) != job.expected_target_generation
            || delivery.external_outcome != "unknown"
        {
            return Err(Error::LeaseLost);
        }
        let (state, effect_id) = match outcome {
            DeliveryDisposition::Delivered { provider_effect_id } => {
                ("delivered", Some(provider_effect_id))
            }
            DeliveryDisposition::DefinitivelyRefused => ("definitively_refused", None),
        };
        let updated = sqlx::query!(
            "UPDATE checklist.delivery_effect_attempts SET outcome = $7, provider_effect_id = $8
             WHERE project_id = $1 AND delivery_id = $2 AND job_id = $3 AND lease_epoch = $4
               AND intent_id = $5 AND recipient_generation = $6 AND outcome = 'unknown'",
            project,
            job.target_id,
            lease.id,
            lease.epoch,
            permit.intent_id,
            delivery.generation,
            state,
            effect_id
        )
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(Error::LeaseLost);
        }
        sqlx::query!(
            "UPDATE checklist.deliveries SET external_outcome = $3, provider_effect_id = $4
             WHERE project_id = $1 AND id = $2",
            project,
            job.target_id,
            state,
            effect_id
        )
        .execute(&mut *tx)
        .await?;
        finish_lease(&mut tx, lease).await?;
        tx.commit().await?;
        Ok(())
    }
}

fn delivery_authority<'a>(
    caller: Caller<'a>,
    scope: Scope<'a>,
) -> Result<(&'a str, &'a str), Error> {
    if let Caller::Issuer {
        kind: IssuerKind::Machine,
        id,
        ..
    } = caller
        && let Some(project) = scope.project()
    {
        return Ok((project, id));
    }
    Err(Error::Unauthorized)
}
