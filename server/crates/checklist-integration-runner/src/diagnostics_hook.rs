//! `checklist-store-core` diagnostics hook registered by `checklist-store-runtime` (CL-1016).

use crate::{DiagnosticsInput, build_integration_diagnostics};
use checklist_store_core::{Error, integration_hooks::IntegrationDiagnosticsHook};
use checklist_store_integrations as si;
use futures_util::future::BoxFuture;
use serde_json::Value;
use sqlx::PgConnection;

pub struct DiagnosticsHook;

pub static DIAGNOSTICS_HOOK: DiagnosticsHook = DiagnosticsHook;

impl IntegrationDiagnosticsHook for DiagnosticsHook {
    fn load_diagnostics<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value, Error>> {
        Box::pin(load_integrations(db, project))
    }
}

async fn load_integrations(db: &mut PgConnection, project: Option<&str>) -> Result<Value, Error> {
    let map = si::IntegrationStoreError::into_store_error;
    let (settings, connections) = (
        si::get_installation_settings(db).await.map_err(map)?,
        si::list_connections(db, None, None, 200)
            .await
            .map_err(map)?,
    );
    let (links, scope) = match project {
        Some(p) => (
            si::list_links_for_project(db, p).await.map_err(map)?,
            si::CheckRunScopeKind::Project,
        ),
        None => (
            si::list_all_non_removed_links(db).await.map_err(map)?,
            si::CheckRunScopeKind::Global,
        ),
    };
    let latest = si::latest_check_run(db, scope, project)
        .await
        .map_err(map)?;
    let (last_run, active_run) = match latest {
        Some(r)
            if !matches!(
                r.state,
                si::CheckRunState::Succeeded | si::CheckRunState::Failed
            ) =>
        {
            (
                si::latest_finished_check_run(db, scope, project)
                    .await
                    .map_err(map)?,
                Some(r),
            )
        }
        other => (other, None),
    };
    let diag = build_integration_diagnostics(
        &DiagnosticsInput {
            settings,
            last_run,
            active_run,
            links,
            connections,
        },
        time::OffsetDateTime::now_utc(),
    );
    serde_json::to_value(diag).map_err(|_| Error::Conflict)
}
