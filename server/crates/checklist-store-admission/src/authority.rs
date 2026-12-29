use checklist_store_core::Error;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IssuerKind {
    OwnerDevice,
    BrowserReader,
    AgentSession,
    Machine,
}

impl IssuerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OwnerDevice => "owner_device",
            Self::BrowserReader => "browser_reader",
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

    pub fn grant_generation(self) -> Option<i64> {
        match self {
            Self::Project {
                grant_generation, ..
            } => Some(grant_generation),
            Self::Installation => None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct DesignatedProject<'a> {
    pub id: &'a str,
    pub home: &'a str,
    pub home_grant_generation: i64,
    pub designation_id: Uuid,
    pub designation_generation: i64,
    pub method: &'static str,
}

/// Journal visibility uses the target project. The ingress policy checks the
/// home grant, and admission also locks the independently versioned designation.
#[derive(Clone, Copy)]
pub enum CommandScope<'a> {
    Ordinary(Scope<'a>),
    Designated(DesignatedProject<'a>),
}

impl<'a> CommandScope<'a> {
    pub fn project(self) -> Option<&'a str> {
        match self {
            Self::Ordinary(scope) => scope.project(),
            Self::Designated(designation) => Some(designation.id),
        }
    }

    pub fn grant_scope(self) -> Scope<'a> {
        match self {
            Self::Designated(designation) => Scope::Project {
                id: designation.home,
                grant_generation: designation.home_grant_generation,
            },
            Self::Ordinary(scope) => scope,
        }
    }

    pub fn designated_method(self) -> Option<&'static str> {
        match self {
            Self::Designated(designation) => Some(designation.method),
            Self::Ordinary(_) => None,
        }
    }

    pub async fn check_designation(
        self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let Self::Designated(DesignatedProject {
            id,
            home,
            home_grant_generation,
            designation_id,
            designation_generation,
            method,
        }) = self
        else {
            return Ok(());
        };
        let Caller::Issuer {
            id: session,
            kind: IssuerKind::AgentSession,
            generation,
            ..
        } = caller
        else {
            return Err(Error::Unauthorized);
        };
        if id == home
            || !designated_request_method(method)
            || !matches!(access, Access::Command { method: name } | Access::Receipt { method: name } if name == method)
        {
            return Err(Error::Unauthorized);
        }
        let replacing = method == "orchestrator_designation_apply_answer"
            && matches!(access, Access::Command { .. });
        let current = checklist_store_routing::designation::request_designation(
            db, session, generation, method, replacing,
        )
        .await?;
        if current.is_none_or(|(current, grant)| {
            current.id != designation_id
                || current.generation != designation_generation
                || current.home_project != home
                || grant != home_grant_generation
        }) {
            return Err(Error::Unauthorized);
        }
        // Acknowledgment needs a live receiving grant as well as the write action.
        if method == "message_ack"
            && checklist_store_routing::designation::request_designation(
                db,
                session,
                generation,
                "session_inbox",
                false,
            )
            .await?
            .is_none()
        {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
}

pub fn designated_request_method(method: &str) -> bool {
    checklist_domain::communication::designation::DESIGNATED_METHODS.contains(&method)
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
    fn prepares_new(&self) -> bool {
        false
    }

    /// After the publication fence and admission MAC, before the issuer and
    /// journal locks. Only a new execution needs domain discovery.
    fn prepare_new(
        &self,
        _db: &mut PgConnection,
    ) -> impl std::future::Future<Output = Result<(), Error>> + Send {
        std::future::ready(Ok(()))
    }

    fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> impl std::future::Future<Output = Result<(), Error>> + Send;

    /// Called only for an authorized fresh intent without an admission proof.
    /// The owner policy may recognize a command ID reserved by a protected plan.
    fn reserved_command_id(
        &self,
        _db: &mut PgConnection,
    ) -> impl std::future::Future<Output = Result<bool, Error>> + Send {
        std::future::ready(Ok(false))
    }
}

pub async fn check_caller(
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
    let issuer_principal = issuer_principal(kind, scope, id, caller.principal())?;
    let issuer = sqlx::query!(
        "SELECT 1 AS allowed FROM checklist.issuer_bindings
         WHERE id = $1 AND principal = $2 AND kind = $3 AND generation = $4 AND revoked_at IS NULL
         FOR SHARE",
        id,
        issuer_principal,
        kind.as_str(),
        generation
    )
    .fetch_optional(&mut *db)
    .await?;
    if issuer.is_none() {
        return Err(Error::Unauthorized);
    }
    check_project_grant(db, kind, id, scope).await?;
    Ok(())
}

fn issuer_principal<'a>(kind: IssuerKind, scope: Scope<'_>, id: &'a str, principal: &'a str) -> Result<&'a str, Error> {
    if kind == IssuerKind::BrowserReader && scope.project().is_none() {
        return Err(Error::Unauthorized);
    }
    Ok(if kind == IssuerKind::BrowserReader { id } else { principal })
}

async fn check_project_grant(db: &mut PgConnection, kind: IssuerKind, id: &str, scope: Scope<'_>) -> Result<(), Error> {
    let Scope::Project { id: project, grant_generation } = scope else { return Ok(()); };
    if kind == IssuerKind::BrowserReader {
        return check_browser_project(db, project, grant_generation).await;
    }
    let grant = sqlx::query!(
        "SELECT 1 AS allowed FROM checklist.project_grants
             WHERE project_id = $1 AND issuer_id = $2
               AND generation = $3 AND revoked_at IS NULL FOR SHARE",
        project, id, grant_generation
    ).fetch_optional(db).await?;
    grant.map(|_| ()).ok_or(Error::Unauthorized)
}

async fn check_browser_project(db: &mut PgConnection, project: &str, grant_generation: i64) -> Result<(), Error> {
    if grant_generation != 1 { return Err(Error::Unauthorized); }
    let live: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM checklist.projects WHERE id = $1 AND NOT archived FOR SHARE",
    ).bind(project).fetch_optional(db).await?;
    live.map(|_| ()).ok_or(Error::Unauthorized)
}
