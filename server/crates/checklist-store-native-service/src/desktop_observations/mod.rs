//! Verified native target admission and durable desktop dispatch.
mod delivery;
mod hints;
mod observations;
use checklist_domain::identity::Digest;
use checklist_store_admission::{Caller, IssuerKind, Scope, check_caller};
use checklist_store_core::{AuthError, Error};
pub use checklist_store_native::desktop::{
    ClaudeStatus, DeliveryResult, DesktopProvider, FailedObservationWrite, Followup, LeaseAction,
    Observation, ObservationFailureReceipt, OpenOutcome, ProcessProof, RegistryProof, RelayResult,
    Target,
};
pub use delivery::{container_result, desktop_lease, desktop_result};
pub use hints::{
    DeliveryHint, HintAuthority, HintFor, HintPage, hint_page, hint_target, inactive_hint,
};
pub use observations::desktop_observation;
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;
/// Captured inside the authenticated façade boundary; data is never an auth credential.
pub struct CallerSnapshot {
    pub id: String,
    pub principal: String,
    pub generation: i64,
    pub epoch: i64,
}
impl CallerSnapshot {
    fn issuer_id(&self) -> &str {
        &self.id
    }
    fn principal(&self) -> &str {
        &self.principal
    }
    fn generation(&self) -> i64 {
        self.generation
    }
    fn authority_epoch(&self) -> i64 {
        self.epoch
    }
}
pub struct DesktopTransaction {
    pub tx: Transaction<'static, Postgres>,
    pub epoch: i64,
}
pub trait NativePolicy: Send + Sync {
    /// Verify the presented bearer after taking the route's project fences.
    fn require_machine_access(
        &self,
        db: &mut PgConnection,
        epoch: i64,
    ) -> impl Future<Output = Result<CallerSnapshot, AuthError>> + Send;

    fn require_worker_action(
        &self,
        db: &mut PgConnection,
        recipient: &Recipient,
        project: &str,
    ) -> impl Future<Output = Result<(), Error>> + Send;
}
/// Authority and target are locked before leases and message/delivery rows.
/// Closure permits replay against the exact recorded ended generation only.
pub(crate) async fn require_target(
    db: &mut PgConnection,
    machine: &CallerSnapshot,
    authority_epoch: i64,
    target: &Target,
    allow_ended: bool,
) -> Result<Recipient, Error> {
    let scope = target.provider.desktop_scope().ok_or(Error::Unauthorized)?;
    let scopes = [scope.to_owned()];
    require_scoped_target(db, (machine, authority_epoch), target, allow_ended, &scopes).await
}

/// The provider's container scope that a container host's issuer serves.
pub(crate) fn container_scope(provider: DesktopProvider) -> String {
    format!("{}_container", provider.name())
}

/// `require_target` for a binding in any of `scopes`.
pub(crate) async fn require_scoped_target(
    db: &mut PgConnection,
    (machine, authority_epoch): (&CallerSnapshot, i64),
    target: &Target,
    allow_ended: bool,
    scopes: &[String],
) -> Result<Recipient, Error> {
    let machine_grant = require_machine_grant(db, machine, authority_epoch, target).await?;
    let (principal, grant_generation): (String, i64) = sqlx::query_as(
        "SELECT i.principal::text,g.generation::bigint
         FROM checklist.sessions s
         JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
         JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         JOIN checklist.identity_machines m ON m.issuer_id=s.machine_id
         JOIN checklist.session_projects p ON p.session_id=s.id AND p.project_id=$1
         JOIN checklist.workspace_grants w ON w.id=b.workspace_id AND w.id=p.workspace_id
            AND w.machine_id=m.issuer_id AND w.project_id=p.project_id
         JOIN checklist.project_grants g ON g.issuer_id=s.id AND g.project_id=p.project_id
            AND g.workspace_id=w.id
         WHERE s.id=$2 AND s.machine_id=$3 AND b.machine_generation=$4
            AND b.machine_grant_generation=$5 AND s.provider=$6
            AND s.native_installation=$7 AND s.native_conversation_id=$8
            AND s.native_subagent_id IS NULL AND s.parent_session_id IS NULL
            AND w.binding_scope=ANY($9) AND b.attestation->>'binding_scope'=w.binding_scope
            AND w.revision=b.workspace_revision AND w.revoked_at IS NULL
            AND g.revoked_at IS NULL AND checklist.capability_allows(g.capabilities, 'session_inbox', true)
            AND b.attestation->'roles' ? 'worker' AND m.providers ? $6
            AND i.generation=s.authorization_generation AND i.principal=s.principal AND i.revoked_at IS NULL
            AND p.generation=$10 AND
              ((s.authorization_generation=$10 AND s.state IN ('active','connected')
                  AND s.ended_at IS NULL AND p.status='active')
               OR ($11 AND s.state='ended' AND s.details->>'native_closure_old_generation'=$10::bigint::text))
         FOR UPDATE OF s FOR SHARE OF i,b,m,p,w,g",
    )
    .bind(&target.project_id)
    .bind(&target.session_id)
    .bind(machine.issuer_id())
    .bind(machine.generation())
    .bind(machine_grant)
    .bind(target.provider.name())
    .bind(&target.installation)
    .bind(target.conversation.to_string())
    .bind(scopes)
    .bind(target.recipient_generation)
    .bind(allow_ended)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    Ok(Recipient {
        subject: CallerSnapshot {
            id: target.session_id.clone(),
            principal,
            generation: target.recipient_generation,
            epoch: authority_epoch,
        },
        grant_generation,
    })
}

pub struct Recipient {
    pub subject: CallerSnapshot,
    pub grant_generation: i64,
}

impl Recipient {
    async fn require_message_send(
        &self,
        db: &mut PgConnection,
        project: &str,
        policy: &impl NativePolicy,
    ) -> Result<(), Error> {
        let scope = Scope::Project {
            id: project,
            grant_generation: self.grant_generation,
        };
        check_caller(
            db,
            self.subject.authority_epoch(),
            Caller::Issuer {
                principal: self.subject.principal(),
                kind: IssuerKind::AgentSession,
                id: self.subject.issuer_id(),
                generation: self.subject.generation(),
                authority_epoch: self.subject.authority_epoch(),
            },
            scope,
        )
        .await?;
        policy.require_worker_action(db, self, project).await
    }
}

async fn lock_codex_thread(
    db: &mut PgConnection,
    machine: &str,
    conversation: Uuid,
) -> Result<(), Error> {
    let digest = Digest::canonical(&("codex-desktop-dispatch", machine, conversation))?;
    let key = i64::from_be_bytes(
        digest.as_bytes()[..8]
            .try_into()
            .expect("fixed digest size"),
    );
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(key)
        .execute(db)
        .await?;
    Ok(())
}

fn valid_item(item: &str) -> bool {
    !item.is_empty()
        && item.len() <= 160
        && item
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn require_machine_grant(
    db: &mut PgConnection,
    machine: &CallerSnapshot,
    authority_epoch: i64,
    target: &Target,
) -> Result<i64, Error> {
    let machine_grant: i64 = sqlx::query_scalar(
        "SELECT generation::bigint FROM checklist.project_grants
         WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL",
    )
    .bind(&target.project_id)
    .bind(machine.issuer_id())
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Unauthorized)?;
    check_caller(
        db,
        authority_epoch,
        Caller::Issuer {
            principal: machine.principal(),
            kind: IssuerKind::Machine,
            id: machine.issuer_id(),
            generation: machine.generation(),
            authority_epoch: machine.authority_epoch(),
        },
        Scope::Project {
            id: &target.project_id,
            grant_generation: machine_grant,
        },
    )
    .await?;
    Ok(machine_grant)
}
