use checklist_api_objects::ticket_key::resolve_ticket_id;
use checklist_object_operations::versions::Issuer;
use checklist_object_recovery::cleanup::{self, Filter};
use checklist_store_core::AuthError;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(Debug)]
pub enum CreateError {
    Authentication(AuthError),
    Retention(cleanup::Error),
    Key(&'static str, Value),
}

impl CreateError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Authentication(error) => error.code(),
            Self::Retention(error) => error.code(),
            Self::Key(code, _) => code,
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::Key("NOT_FOUND", _) => 404,
            Self::Key("INVALID_INPUT", _) => 400,
            _ => 409,
        }
    }

    pub fn details(&self) -> Option<Value> {
        match self {
            Self::Retention(cleanup::Error::ScheduleLimit) => {
                Some(json!({"max_items":20000,"narrow_by":["ticket_id","kind","due_before"]}))
            }
            Self::Key(_, details) => Some(details.clone()),
            _ => None,
        }
    }
}

pub(super) async fn authorize_and_resolve(
    db: &mut PgConnection,
    owner: &Issuer<'_>,
    project: &str,
    filter: &Filter,
) -> Result<Filter, CreateError> {
    owner.lock(db, project).await.map_err(|err| match err {
        checklist_object_operations::versions::Error::Store(error) => {
            CreateError::Retention(cleanup::Error::Database(error))
        }
        _ => CreateError::Retention(cleanup::Error::Forbidden),
    })?;
    let mut resolved = filter.clone();
    if let Some(ticket) = resolved.ticket_id.as_mut() {
        match resolve_ticket_id(db, project, ticket)
            .await
            .map_err(|e| CreateError::Authentication(e.into()))?
        {
            Ok(id) => *ticket = id,
            Err((code, _)) => return Err(CreateError::Key(code, json!({"field": "ticket_id"}))),
        }
    }
    Ok(resolved)
}
