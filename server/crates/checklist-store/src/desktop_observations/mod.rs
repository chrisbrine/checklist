//! Machine-only observations and dispatch admission for the enrolled Mac host.

mod delivery;
mod observations;

use crate::{
    Error,
    admission::{Caller, IssuerKind, Scope, check_caller},
    base::Lane,
    identity::{AgentAction, AuthError, IdentityService, Subject, require_worker_action},
    projects::lock_project_work,
};
use checklist_domain::identity::{Audience, Digest, Permission};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

pub use delivery::{
    DeliveryResult, FailedObservationWrite, Followup, LeaseAction, ObservationFailureReceipt,
    RelayResult,
};
pub use observations::{ClaudeStatus, Observation, OpenOutcome, ProcessProof, RegistryProof};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopProvider {
    Codex,
    Claude,
}

impl DesktopProvider {
    fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }

    fn scope(self) -> &'static str {
        match self {
            Self::Codex => "codex_desktop",
            Self::Claude => "claude_desktop",
        }
    }
}

/// The exact existing enrollment, never an address chosen by message text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub project_id: String,
    pub session_id: String,
    pub recipient_generation: i64,
    pub installation: String,
    pub conversation: Uuid,
    pub provider: DesktopProvider,
}

impl Target {
    fn check(&self) -> Result<(), Error> {
        if [&self.project_id, &self.session_id, &self.installation]
            .into_iter()
            .any(|s| s.is_empty() || s.len() > 512 || s.contains('\0'))
            || self.conversation.is_nil()
            || self.recipient_generation < 1
        {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }
}

impl IdentityService {
    pub(crate) async fn desktop_transaction(
        &self,
        bearer: &str,
        target: &Target,
        lock_project: bool,
    ) -> Result<(Transaction<'static, Postgres>, Subject, i64), AuthError> {
        // Check authentication before discovering or locking project work.
        let machine = self.authenticate(bearer, Audience::Machine).await?;
        target.check()?;
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        if lock_project {
            lock_project_work(&mut tx, &target.project_id)
                .await
                .map_err(|error| match error {
                    Error::NotFound => Error::Unauthorized,
                    error => error,
                })?;
        }
        Ok((tx, machine, installation.authority_epoch))
    }
}

/// Authority and target are locked before leases and message/delivery rows.
/// Closure permits replay against the exact recorded ended generation only.
pub(crate) async fn require_target(
    db: &mut PgConnection,
    machine: &Subject,
    authority_epoch: i64,
    target: &Target,
    allow_ended: bool,
) -> Result<Recipient, Error> {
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
            principal: &machine.principal,
            kind: IssuerKind::Machine,
            id: machine.issuer_id(),
            generation: machine.generation(),
            authority_epoch: machine.epoch,
        },
        Scope::Project {
            id: &target.project_id,
            grant_generation: machine_grant,
        },
    )
    .await?;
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
            AND w.binding_scope=$9 AND b.attestation->>'binding_scope'=$9
            AND w.revision=b.workspace_revision AND w.revoked_at IS NULL
            AND g.revoked_at IS NULL AND g.capabilities ? 'session_inbox'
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
    .bind(target.provider.scope())
    .bind(target.recipient_generation)
    .bind(allow_ended)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    Ok(Recipient {
        subject: Subject {
            audience: Audience::Agent,
            id: target.session_id.clone(),
            principal,
            generation: target.recipient_generation,
            epoch: authority_epoch,
        },
        grant_generation,
    })
}

pub(crate) struct Recipient {
    subject: Subject,
    grant_generation: i64,
}

impl Recipient {
    async fn require_message_send(
        &self,
        db: &mut PgConnection,
        project: &str,
    ) -> Result<(), Error> {
        let scope = Scope::Project {
            id: project,
            grant_generation: self.grant_generation,
        };
        check_caller(
            db,
            self.subject.epoch,
            Caller::Issuer {
                principal: &self.subject.principal,
                kind: IssuerKind::AgentSession,
                id: self.subject.issuer_id(),
                generation: self.subject.generation(),
                authority_epoch: self.subject.epoch,
            },
            scope,
        )
        .await?;
        require_worker_action(
            db,
            &self.subject,
            scope,
            AgentAction {
                method: "message_send",
                capability: "message_send",
                role: "worker",
                permission: Permission::Write,
            },
        )
        .await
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
