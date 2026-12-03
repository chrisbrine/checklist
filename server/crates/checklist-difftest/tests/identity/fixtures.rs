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
