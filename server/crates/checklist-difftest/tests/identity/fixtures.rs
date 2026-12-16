#[path = "../identity_support/agent.rs"]
mod agent;
pub use self::agent::*;

use checklist_store_admission::{
    CommandOutcome, ReceiptBody, RemovalScope, Terminal, TransactionWork,
};
use checklist_store_core::Error;
use checklist_store_identity::owner::OwnerCommand;
use serde_json::{Value, json};

impl Fixture {
    pub fn registry(
        &self,
        origin: checklist_domain::identity::Origin,
    ) -> checklist_api_registry::registry::Registry {
        self.registry_with_identity(origin, self.service.clone())
    }

    pub fn registry_with_identity(
        &self,
        origin: checklist_domain::identity::Origin,
        identity: std::sync::Arc<checklist_store_runtime::identity::IdentityService>,
    ) -> checklist_api_registry::registry::Registry {
        use axum::{Json, response::IntoResponse};
        use checklist_api_registry::registry::{Config, Registry};

        let config = Config {
            pool: self.pool.clone(),
            store: self.store.clone(),
            identity,
            verifier: *RECOVERY_TEST_KEY,
            cursor_key: [73; 32],
            key_version: 1,
            origin,
            transfer_origin: None,
            objects: None,
        };
        let wakes = tokio::sync::watch::channel(()).1;
        Registry::new(
            config,
            wakes,
            |_, value| Json(value).into_response(),
            |_, bytes| bytes.to_owned().into_response(),
            |extensions, bytes| {
                extensions
                    .get::<std::sync::Arc<tokio::sync::Semaphore>>()?
                    .clone()
                    .try_acquire_many_owned(bytes.try_into().ok()?)
                    .ok()
            },
        )
    }

    pub async fn count_owner_proofs(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.owner_proofs")
            .fetch_one(&self.pool)
            .await
            .expect("proof count")
    }

    pub async fn count_responses(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM checklist.request_responses WHERE origin='owner_verified'",
        )
        .fetch_one(&self.pool)
        .await
        .expect("response count")
    }
}

impl Signed {
    pub fn command<'a>(
        &'a self,
        method: &'a str,
        project: Option<&'a str>,
        args: &'a Value,
    ) -> OwnerCommand<'a> {
        let mutation = self.mutation();
        OwnerCommand {
            method,
            project,
            command_id: mutation.command_id,
            admission: mutation.admission,
            signature: mutation.signature,
            args,
            legacy_digest: None,
            removes_content: false,
            removal_scope: if project.is_some() {
                RemovalScope::Project
            } else {
                RemovalScope::Store
            },
        }
    }
}

pub fn terminal() -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(json!({"ok":true})),
    )))
}

pub fn error_code<T>(result: Result<T, impl Into<Error>>, expected: &str) {
    match result {
        Ok(_) => panic!("expected {expected}"),
        Err(error) => {
            let error = error.into();
            assert_eq!(error.code(), expected, "SQLSTATE {:?}", error.sqlstate());
        }
    }
}

/// A one-connection pool on a new, empty disposable database; `purpose` names it in failures.
pub async fn disposable_pool(purpose: &str) -> sqlx::PgPool {
    let endpoint = disposable_endpoint();
    let database = create_disposable_database(&endpoint).await;
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(endpoint.database(&database))
        .await
        .unwrap_or_else(|error| panic!("connect disposable {purpose} database: {error}"))
}
