use super::{Error, Grant};
use checklist_object_operations::versions::hash_bytes;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum IssuerKind {
    Owner,
    Agent,
    Browser,
}

impl IssuerKind {
    pub(super) fn parse(kind: &str) -> Result<Self, Error> {
        match kind {
            "owner_device" => Ok(Self::Owner),
            "agent_session" => Ok(Self::Agent),
            "browser_reader" => Ok(Self::Browser),
            "machine" => Err(Error::Forbidden),
            _ => Err(Error::Forbidden),
        }
    }
}

impl Grant {
    pub(super) async fn lock_managed_authority(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        project: &str,
        kind: IssuerKind,
        installation: (i64, Uuid),
    ) -> Result<(), Error> {
        let (role, capability) = self.managed_role(kind, project)?;
        let owner_put = kind == IssuerKind::Browser
            && self.put
            && self.binding.agent_scope.is_none()
            && self.binding.browser_scope.is_none();
        let use_browser_read = kind == IssuerKind::Browser && !owner_put;
        let statement = if use_browser_read {
            "SELECT 1 FROM checklist.object_authority($1,$2,$3,$4,$5,$6,$12) a
             WHERE a.principal=$7 AND a.issuer_generation=$8 AND a.grant_generation=$9
               AND a.epoch=$10 AND a.incarnation=$11"
        } else {
            "SELECT 1 FROM checklist.object_authority($1,$2,$3,$4,$5,$6) a
             WHERE a.principal=$7 AND a.issuer_generation=$8 AND a.grant_generation=$9
               AND a.epoch=$10 AND a.incarnation=$11"
        };
        let mut query = sqlx::query_scalar::<_, i32>(sqlx::AssertSqlSafe(statement))
            .bind(&self.issuer)
            .bind(project)
            .bind(kind == IssuerKind::Owner || owner_put)
            .bind(role)
            .bind(capability)
            .bind(self.put)
            .bind(&self.principal)
            .bind(self.issuer_generation)
            .bind(self.generation)
            .bind(installation.0)
            .bind(installation.1);
        if use_browser_read {
            query = query.bind(self.id);
        }
        query
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Forbidden)?;
        Ok(())
    }

    pub(super) fn bind_managed_authority<'a>(
        &'a self,
        query: sqlx::query::QueryScalar<'a, Postgres, String, sqlx::postgres::PgArguments>,
        project: &'a str,
        owner: bool,
        (role, capability): (&'a str, &'a str),
        (server_id, incarnation): (Uuid, Uuid),
    ) -> sqlx::query::QueryScalar<'a, Postgres, String, sqlx::postgres::PgArguments> {
        query
            .bind(&self.issuer)
            .bind(project)
            .bind(owner)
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
    }

    pub(super) fn managed_role(
        &self,
        kind: IssuerKind,
        project: &str,
    ) -> Result<(&str, &str), Error> {
        match (kind, &self.binding.agent_scope, &self.binding.browser_scope) {
            (IssuerKind::Owner, None, None) => Ok(("worker", "owner")),
            (IssuerKind::Browser, None, None) if self.put => Ok(("worker", "owner")),
            (IssuerKind::Agent, Some(action), None)
                if [&action.role, &action.capability]
                    .iter()
                    .all(|s| (1..=128).contains(&s.len())) =>
            {
                Ok((&action.role, &action.capability))
            }
            (IssuerKind::Browser, None, Some(scope)) if self.browser_binding(project, scope) => {
                Ok(("browser_reader", "media_read"))
            }
            _ => Err(Error::Forbidden),
        }
    }

    fn browser_binding(
        &self,
        project: &str,
        scope: &checklist_object_operations::backend::BrowserScope,
    ) -> bool {
        let exact = (self.object_id, self.object_version, Some(self.sha256));
        let bound = (
            scope.object_id,
            scope.object_version,
            hash_bytes(&scope.object_sha256).ok(),
        );
        let authority = (&self.issuer, project, self.generation, self.hold.as_deref());
        let recorded = (
            &scope.issuer_id,
            scope.project_id.as_str(),
            scope.grant_generation,
            Some(scope.hold_id.as_str()),
        );
        exact == bound
            && authority == recorded
            && !self.put
            && self.upload.is_none()
            && self.principal == self.issuer
            && !scope.family_id.is_nil()
            && self.binding.locator.is_final_managed()
            && self.binding_record.get("agent_scope").is_none()
    }
}
