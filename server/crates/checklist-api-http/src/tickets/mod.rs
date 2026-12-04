//! Ticket endpoints composed by the 3A project registrar.

use crate::projects::{Routes, command_route, read};
use axum::{
    Router,
    extract::{Path, State},
    routing::get,
};
use checklist_store_projects::Read;

pub(crate) fn register(mut routes: Router<Routes>, composed: bool) -> Router<Routes> {
    routes=routes
        .route("/v1/tickets",get(|State(s):State<Routes>,request|async { read(s,Read::Tickets(None),request).await }))
        .route("/v1/projects/{project_id}/tickets",get(|State(s):State<Routes>,Path(p):Path<String>,request|async move {
            read(s,Read::Tickets(Some(&p)),request).await
        }))
        .route("/v1/projects/{project_id}/tickets/{task_ref}",get(|State(s):State<Routes>,Path((p,t)):Path<(String,String)>,request|async move {
            read(s,Read::Ticket(&p,&t),request).await
        }))
        .route("/v1/projects/{project_id}/tickets/{task_id}/attachments",get(|State(s):State<Routes>,Path((p,t)):Path<(String,String)>,request|async move {
            read(s,Read::Attachments(&p,&t),request).await
        }))
        .route("/v1/projects/{project_id}/relations",get(|State(s):State<Routes>,Path(p):Path<String>,request|async move {
            read(s,Read::Relations(&p,None),request).await
        }))
        .route("/v1/projects/{project_id}/tickets/{task_ref}/relations",get(|State(s):State<Routes>,Path((p,t)):Path<(String,String)>,request|async move {
            read(s,Read::Relations(&p,Some(&t)),request).await
        }));
    for method in [
        "task_create",
        "task_edit",
        "task_transition",
        "task_archive",
        "task_link",
        "relation_import",
        "task_bulk_edit",
        "task_bulk_undo",
    ] {
        if !composed || !matches!(method, "task_archive" | "task_bulk_edit" | "task_bulk_undo") {
            routes = command_route(routes, method);
        }
    }
    routes
}
