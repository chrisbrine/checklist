//! Runtime-injected hooks decoupling store services from integration crates (CL-1016).

use crate::Error;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::OnceLock;

/// One committed status transition observed in a ticket mutation transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StatusTransitionEvent<'a> {
    pub task_id: &'a str,
    pub revision: i64,
    pub from_status_id: &'a str,
    pub to_status_id: &'a str,
}

/// Summary card fields returned by writeback projection for detail & review context views.
#[derive(Clone, Debug)]
pub struct ExternalCardSummary {
    pub provider_id: String,
    pub provider_name: String,
    pub category: String,
    pub host: String,
    pub value: Value,
}

/// Inputs for enqueueing done-transition external writebacks from a manifest.
#[derive(Clone, Copy, Debug)]
pub struct DoneManifest<'a> {
    pub project_id: &'a str,
    pub task_id: &'a str,
    pub transition_revision: i64,
    pub manifest_details: &'a Value,
    pub override_note: Option<&'a str>,
}

pub trait WritebackHooks: Send + Sync {
    fn parse_external_note_arg(&self, args: &Value) -> Result<Option<String>, String>;
    fn enqueue_done_for_manifest<'a>(
        &'a self,
        db: &'a mut PgConnection,
        manifest: DoneManifest<'a>,
    ) -> BoxFuture<'a, Result<(), Error>>;
    fn enqueue_for_status_transitions<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project_id: &'a str,
        transitions: &'a [StatusTransitionEvent<'a>],
    ) -> BoxFuture<'a, Result<(), Error>>;
    fn review_context_external_cards<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project_id: &'a str,
        task_id: &'a str,
        clear_planned: bool,
    ) -> BoxFuture<'a, Result<Vec<ExternalCardSummary>, Error>>;
}

pub trait IntegrationDiagnosticsHook: Send + Sync {
    fn load_diagnostics<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value, Error>>;
}

static WRITEBACK: OnceLock<&'static dyn WritebackHooks> = OnceLock::new();
static DIAGNOSTICS: OnceLock<&'static dyn IntegrationDiagnosticsHook> = OnceLock::new();

pub fn register_writeback(hooks: &'static dyn WritebackHooks) {
    let _ = WRITEBACK.set(hooks);
}

pub fn register_diagnostics(hook: &'static dyn IntegrationDiagnosticsHook) {
    let _ = DIAGNOSTICS.set(hook);
}

pub fn parse_external_note_arg(args: &Value) -> Result<Option<String>, String> {
    if let Some(hooks) = WRITEBACK.get() {
        return hooks.parse_external_note_arg(args);
    }
    match args.get("external_note") {
        None | Some(Value::Null) => Ok(None),
        Some(_) => Err("integration writeback hooks not registered".to_owned()),
    }
}

pub async fn enqueue_done_for_manifest(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
    transition_revision: i64,
    manifest_details: &Value,
    override_note: Option<&str>,
) -> Result<(), Error> {
    let Some(hooks) = WRITEBACK.get() else {
        return Ok(());
    };
    hooks
        .enqueue_done_for_manifest(
            db,
            DoneManifest {
                project_id,
                task_id,
                transition_revision,
                manifest_details,
                override_note,
            },
        )
        .await
}

pub async fn enqueue_for_status_transitions(
    db: &mut PgConnection,
    project_id: &str,
    transitions: &[StatusTransitionEvent<'_>],
) -> Result<(), Error> {
    let Some(hooks) = WRITEBACK.get() else {
        return Ok(());
    };
    hooks
        .enqueue_for_status_transitions(db, project_id, transitions)
        .await
}

pub async fn review_context_external_cards(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
    clear_planned: bool,
) -> Result<Vec<ExternalCardSummary>, Error> {
    let Some(hooks) = WRITEBACK.get() else {
        return Ok(Vec::new());
    };
    hooks
        .review_context_external_cards(db, project_id, task_id, clear_planned)
        .await
}

pub async fn load_integration_diagnostics(
    db: &mut PgConnection,
    project: Option<&str>,
) -> Result<Value, Error> {
    let Some(hook) = DIAGNOSTICS.get() else {
        return Ok(json!({}));
    };
    hook.load_diagnostics(db, project).await
}
