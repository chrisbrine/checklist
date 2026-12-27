use super::super::{
    AgentAction, AgentScope, ReceiptAddress,
    authorization::{
        agent_store_check_scope, check_verified_agent_project, designated_agent_scope,
    },
    caller,
    live_actions::locked_project_actions,
};
use checklist_store_admission::{
    Access, Authorize, Caller, CommandId, CommandScope, Receipt, Scope, StatusLookup,
    read_status_in_tx,
};
use checklist_store_core::Error;
use checklist_store_identity::{CredentialIdentity, CredentialsStore};
use sqlx::PgConnection;

pub(super) async fn read_agent_receipt(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    address: &ReceiptAddress,
    actions: &[AgentAction],
) -> Result<(Receipt, bool), Error> {
    let (observed, action) = match address.project.as_deref() {
        Some(project) => {
            let (obs, action) =
                select_agent_scope(db, subject, project, &address.method, actions).await?;
            (Some((project, obs)), action)
        }
        None => {
            let &action = actions
                .iter()
                .find(|a| a.method == address.method)
                .ok_or(Error::Unauthorized)?;
            agent_store_check_scope(db, subject, &address.method, action).await?;
            (None, action)
        }
    };
    let scope = match observed.as_ref() {
        Some((project, obs)) => obs.bind(project, action.method),
        None => CommandScope::Ordinary(Scope::Installation),
    };
    let lookup = StatusLookup {
        authority_epoch: subject.epoch,
        caller: caller(subject),
        scope,
        id: address.command_id.parse()?,
    };
    let policy = InTxPolicy::Agent {
        subject,
        action,
        verified_method: &address.method,
    };
    read_status_in_tx(db, lookup, &policy).await
}

async fn select_agent_scope(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    method: &str,
    actions: &[AgentAction],
) -> Result<(AgentScope, AgentAction), Error> {
    let ambiguous_alias = matches!(method, "group_edit" | "triage_save");
    let direct = locked_project_actions(db, &subject.id, project).await?;
    let mut chosen = None;
    for &action in actions {
        let result = match &direct {
            Some(live) if live.permits(action) && action.method == method => {
                Ok(AgentScope::Project(live.generation))
            }
            Some(_) => Err(Error::Unauthorized),
            None => authorize_designated_candidate(db, subject, project, method, action).await,
        };
        if matches!(result, Err(Error::Unauthorized)) && !ambiguous_alias {
            continue;
        }
        chosen = Some((result?, action));
        if !ambiguous_alias {
            break;
        }
    }
    chosen.ok_or(Error::Unauthorized)
}

async fn authorize_designated_candidate(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    method: &str,
    action: AgentAction,
) -> Result<AgentScope, Error> {
    let observed = designated_agent_scope(db, subject, project, action).await?;
    let scope = observed.bind(project, action.method);
    check_verified_agent_project(db, subject, scope.grant_scope(), action).await?;
    if action.method != method {
        return Err(Error::NotFound);
    }
    scope
        .check_designation(db, caller(subject), Access::Receipt { method })
        .await?;
    Ok(observed)
}

fn matches_subject(caller: Caller<'_>, subject: &CredentialIdentity) -> bool {
    matches!(
        caller,
        Caller::Issuer { id, principal, generation, authority_epoch, .. }
            if id == subject.id && principal == subject.principal
                && generation == subject.generation && authority_epoch == subject.epoch
    )
}

pub(super) enum InTxPolicy<'a> {
    Owner {
        credentials: &'a CredentialsStore,
        subject: &'a CredentialIdentity,
        command_id: CommandId,
    },
    Agent {
        subject: &'a CredentialIdentity,
        action: AgentAction,
        verified_method: &'a str,
    },
}

impl Authorize for InTxPolicy<'_> {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let Access::Receipt { method } = access else {
            return Err(Error::Unauthorized);
        };
        match *self {
            Self::Owner {
                credentials,
                subject,
                command_id,
            } if matches_subject(caller, subject) => {
                credentials
                    .check_original_device(db, subject, command_id)
                    .await
            }
            Self::Agent {
                subject,
                action,
                verified_method,
            } if matches_subject(caller, subject)
                && action.method == method
                && method == verified_method =>
            {
                Ok(())
            }
            Self::Agent {
                subject, action, ..
            } if matches_subject(caller, subject) && action.method == method => {
                check_verified_agent_project(db, subject, scope, action).await
            }
            _ => Err(Error::Unauthorized),
        }
    }
}
