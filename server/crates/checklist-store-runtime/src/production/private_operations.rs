use crate::{
    Error, Store,
    admission::{Access, Authorize, Caller, IssuerKind, Scope, Terminal, TransactionWork},
    identity::{AgentAction, Subject},
    queues::Lease,
};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_operations::{maintenance::PrivateBinding, routing::PRIVATE_METHODS};
use checklist_store_production_service::production::{self as service, PrivatePolicy};
use sqlx::PgConnection;
use uuid::Uuid;
pub struct PrivateOperation<'a>(service::PrivateOperation<'a, Policy>);
impl Store {
    pub async fn claim_private_operation(
        &self,
        owner: Uuid,
    ) -> Result<Option<PrivateOperation<'_>>, Error> {
        service::claim_private_operation(
            &self.primary,
            &self.admission,
            owner,
            Policy::from_binding,
        )
        .await
        .map(|work| work.map(PrivateOperation))
    }
    pub async fn reconcile_private_restore_holds(&self) -> Result<(), Error> {
        service::reconcile_private_restore_holds(&self.primary).await
    }
    pub async fn next_exhausted_backup_create(&self) -> Result<Option<Uuid>, Error> {
        service::next_exhausted_backup_create(&self.admission).await
    }
    pub async fn finish_exhausted_backup_create(&self, operation: Uuid) -> Result<bool, Error> {
        service::finish_exhausted_backup_create(&self.admission, operation).await
    }
    pub async fn terminal_backup_create_ids(&self, ids: &[Uuid]) -> Result<Vec<Uuid>, Error> {
        service::terminal_backup_create_ids(&self.primary, ids).await
    }
    pub async fn backup_retention_step<T>(
        &self,
        lease: &Lease,
        apply: impl for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        service::backup_retention_step(&self.primary, lease, apply).await
    }
    pub async fn finish_backup_retention(
        &self,
        lease: &Lease,
        data: serde_json::Value,
    ) -> Result<(), Error> {
        service::finish_backup_retention(&self.primary, lease, data).await
    }
}
impl PrivateOperation<'_> {
    pub fn id(&self) -> Uuid {
        self.0.id()
    }
    pub fn method(&self) -> &'static str {
        self.0.method()
    }
    pub fn intent(&self) -> &crate::admission::ReceiptBody {
        self.0.intent()
    }
    pub fn project(&self) -> Option<&str> {
        self.0.project()
    }
    pub async fn renew(&mut self) -> Result<(), Error> {
        self.0.renew().await
    }
    pub async fn yield_work(&self) -> Result<(), Error> {
        self.0.yield_work().await
    }
    pub async fn stage<T>(
        &self,
        apply: impl for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.0.stage(apply).await
    }
    pub async fn finish<F>(&self, apply: F) -> Result<(), Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<TransactionWork<Terminal>, Error>,
    {
        self.0.finish(apply).await
    }
    pub async fn begin_restore(
        &self,
    ) -> Result<Result<crate::backup_records::RestoreSelection, Terminal>, Error> {
        self.stage(async |db| {
            crate::backup_records::begin_restore(db, self.0.run(), self.0.lease()).await
        })
        .await
    }

    pub async fn finish_restore(
        &self,
        result: Result<crate::backup_records::VerifiedRestore, Terminal>,
    ) -> Result<(), Error> {
        self.finish(async |db| match result {
            Ok(verified) => {
                crate::backup_records::finish_restore(db, self.0.run(), self.0.lease(), &verified)
                    .await
            }
            Err(refusal) => Ok(TransactionWork::new(refusal)),
        })
        .await?;
        self.0.finish_restore_hold().await
    }
}
fn caller(subject: &Subject) -> Caller<'_> {
    Caller::Issuer {
        id: subject.issuer_id(),
        principal: subject.principal(),
        generation: subject.generation(),
        authority_epoch: subject.authority_epoch(),
        kind: if subject.audience() == Audience::Owner {
            IssuerKind::OwnerDevice
        } else {
            IssuerKind::AgentSession
        },
    }
}

struct Policy {
    method: &'static str,
    subject: Subject,
}

impl Authorize for Policy {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        _: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        if access
            != (Access::RunOperation {
                method: self.method,
            })
        {
            return Err(Error::Unauthorized);
        }
        if self.subject.audience() == Audience::Agent {
            crate::identity::require_worker_action(
                db,
                &self.subject,
                scope,
                AgentAction {
                    method: self.method,
                    capability: self.method,
                    role: "worker",
                    permission: Permission::Write,
                },
            )
            .await?;
            crate::backup_records::require_worker_storage_policy(
                db,
                scope.project().ok_or(Error::Unauthorized)?,
            )
            .await?;
        }
        Ok(())
    }
}

impl Policy {
    fn from_binding(binding: &PrivateBinding) -> Result<Self, Error> {
        let Some(&method) = PRIVATE_METHODS.iter().find(|&&name| name == binding.method) else {
            return Err(Error::NotFound);
        };
        let audience = match binding.kind.as_str() {
            "owner_device" => Audience::Owner,
            "agent_session" => Audience::Agent,
            "setup" if service::is_service_backup(&binding.principal, method) => Audience::Machine,
            _ => return Err(Error::Unauthorized),
        };
        Ok(Self {
            method,
            subject: Subject::from_credential(checklist_store_identity::CredentialIdentity {
                audience,
                id: binding.issuer.clone(),
                principal: binding.principal.clone(),
                generation: binding.generation,
                epoch: binding.epoch,
            })?,
        })
    }
}
impl PrivatePolicy for Policy {
    fn caller(&self) -> Caller<'_> {
        let machine = self.subject.audience() == Audience::Machine;
        service::private_caller(caller(&self.subject), machine)
    }
    fn method(&self) -> &'static str {
        self.method
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(principal: &str, method: &str) -> PrivateBinding {
        PrivateBinding {
            project: None,
            grant: None,
            method: method.into(),
            principal: principal.into(),
            issuer: String::new(),
            kind: "setup".into(),
            generation: 0,
            epoch: 3,
        }
    }

    #[test]
    fn only_the_schedule_principal_runs_a_setup_backup() {
        let policy =
            Policy::from_binding(&binding(service::SERVICE_BACKUP_PRINCIPAL, "backup_create"));
        assert!(matches!(
            policy.as_ref().map(PrivatePolicy::caller),
            Ok(Caller::Setup {
                principal: service::SERVICE_BACKUP_PRINCIPAL,
                authority_epoch: 3
            })
        ));
        for refused in [
            binding("service:other", "backup_create"),
            binding(service::SERVICE_BACKUP_PRINCIPAL, "restore_create"),
        ] {
            assert!(matches!(
                Policy::from_binding(&refused),
                Err(Error::Unauthorized)
            ));
        }
    }
}
