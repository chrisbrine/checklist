use crate::base::Error;
use sqlx::PgConnection;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IssuerKind {
    OwnerDevice,
    AgentSession,
    Machine,
}

impl IssuerKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::OwnerDevice => "owner_device",
            Self::AgentSession => "agent_session",
            Self::Machine => "machine",
        }
    }
}

/// Normalized scope of the request and, when applicable, the grant version
/// observed by the authenticator. Store scope always needs policy approval.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope<'a> {
    Installation,
    Project { id: &'a str, grant_generation: i64 },
}

impl<'a> Scope<'a> {
    pub fn project(self) -> Option<&'a str> {
        match self {
            Self::Project { id, .. } => Some(id),
            Self::Installation => None,
        }
    }

    pub(crate) fn grant_generation(self) -> Option<i64> {
        match self {
            Self::Project {
                grant_generation, ..
            } => Some(grant_generation),
            Self::Installation => None,
        }
    }
}

/// Identity obtained by authenticating the request. The command store rechecks
/// its durable binding under lock. Setup must be authenticated by the policy
/// callback under the same transaction, including its bootstrap credential.
#[derive(Clone, Copy)]
pub enum Caller<'a> {
    Issuer {
        principal: &'a str,
        id: &'a str,
        kind: IssuerKind,
        generation: i64,
        authority_epoch: i64,
    },
    Setup {
        principal: &'a str,
        authority_epoch: i64,
    },
}

impl<'a> Caller<'a> {
    pub fn principal(self) -> &'a str {
        match self {
            Self::Issuer { principal, .. } | Self::Setup { principal, .. } => principal,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access<'a> {
    Mint,
    Command { method: &'a str },
    Receipt { method: &'a str },
    Events,
    RunOperation { method: &'a str },
    ExternalDelivery,
}

/// The ingress implementation rechecks the presented credentials, binding,
/// method capability and any signed owner or bootstrap policy in this
/// transaction. It must take the pertinent locks and do no external I/O.
/// For an exact terminal replay this checks current authority, not consumed
/// domain preconditions or the original command-admission proof.
pub trait Authorize {
    fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> impl std::future::Future<Output = Result<(), Error>> + Send;
}

pub(crate) async fn check_caller(
    db: &mut PgConnection,
    authority_epoch: i64,
    caller: Caller<'_>,
    scope: Scope<'_>,
) -> Result<(), Error> {
    if caller.principal().is_empty() || caller.principal().len() > 512 {
        return Err(Error::Unauthorized);
    }
    let (id, kind, generation, epoch) = match caller {
        Caller::Issuer {
            id,
            kind,
            generation,
            authority_epoch,
            ..
        } => (id, kind, generation, authority_epoch),
        Caller::Setup {
            authority_epoch: epoch,
            ..
        } => {
            return if epoch == authority_epoch && scope == Scope::Installation {
                Ok(())
            } else {
                Err(Error::Unauthorized)
            };
        }
    };
    if epoch != authority_epoch {
        return Err(Error::Unauthorized);
    }
    let issuer = sqlx::query!(
        "SELECT 1 AS allowed FROM checklist.issuer_bindings
         WHERE id = $1 AND principal = $2 AND kind = $3 AND generation = $4 AND revoked_at IS NULL
         FOR SHARE",
        id,
        caller.principal(),
        kind.as_str(),
        generation
    )
    .fetch_optional(&mut *db)
    .await?;
    if issuer.is_none() {
        return Err(Error::Unauthorized);
    }
    if let Scope::Project {
        id: project,
        grant_generation,
    } = scope
    {
        let grant = sqlx::query!(
            "SELECT 1 AS allowed FROM checklist.project_grants
             WHERE project_id = $1 AND issuer_id = $2
               AND generation = $3 AND revoked_at IS NULL FOR SHARE",
            project,
            id,
            grant_generation
        )
        .fetch_optional(db)
        .await?;
        if grant.is_none() {
            return Err(Error::Unauthorized);
        }
    }
    Ok(())
}
