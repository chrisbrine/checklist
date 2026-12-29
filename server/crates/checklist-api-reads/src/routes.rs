use crate::Reads;
use axum::{
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::Response,
};
use checklist_api_registry_core::{bearer, no_store};
use checklist_store_activity_service::activity::HistoryQuery;
use checklist_store_core::Error;
use checklist_store_projects::Read;
use checklist_store_runtime::identity::ActivityAuthority;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resume {
    cursor: Option<String>,
}

pub(crate) async fn events(
    State(reads): State<Reads>,
    query: Result<Query<Resume>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    crate::with_query(reads, query, request, |reads, query, request| async move {
        let (parts, _) = request.into_parts();
        let response = match bearer(&parts.headers)
            .and_then(|access| ActivityAuthority::new(reads.0.config().identity.clone(), access))
        {
            Ok(authority) => {
                reads
                    .0
                    .events()
                    .response(authority, &parts.headers, query.cursor.as_deref())
                    .await
            }
            Err(error) => reads.0.reject(&parts.extensions, error),
        };
        finalize_events_response(response)
    })
    .await
}

fn finalize_events_response(mut response: Response) -> Response {
    if response.status() == StatusCode::FORBIDDEN {
        *response.status_mut() = StatusCode::UNAUTHORIZED;
    }
    if !response
        .headers()
        .contains_key(axum::http::header::CACHE_CONTROL)
    {
        no_store(&mut response);
    }
    response
}

pub(crate) async fn history(
    State(reads): State<Reads>,
    Path(project): Path<String>,
    query: Result<
        Query<checklist_api::activity::HistoryInput>,
        axum::extract::rejection::QueryRejection,
    >,
    request: Request,
) -> Response {
    crate::with_query(reads, query, request, |reads, input, request| async move {
        let (parts, _) = request.into_parts();
        let ext = &parts.extensions;
        let result = async {
            let auth =
                ActivityAuthority::new(reads.0.config().identity.clone(), bearer(&parts.headers)?)?;
            let subject = input.subject()?;
            checklist_api::activity::history_response(
                &reads.0.config().store,
                &auth,
                reads.0.cursor(),
                HistoryQuery {
                    project: &project,
                    subject,
                    after: input.cursor.as_deref(),
                    limit: input.limit,
                },
                |charge| (reads.0.reserve())(ext, charge),
            )
            .await
        }
        .await;
        result.unwrap_or_else(|error| reads.0.refused_read(ext, error))
    })
    .await
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TriageQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    triage_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_archived: Option<bool>,
}

pub(crate) async fn triages(
    State(reads): State<Reads>,
    Path(project): Path<String>,
    query: Result<Query<TriageQuery>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    crate::with_query(reads, query, request, |reads, args, request| async move {
        let (parts, _) = request.into_parts();
        let result = async {
            let access = bearer(&parts.headers)?;
            reads
                .0
                .config()
                .identity
                .read_project_resource(access, Read::Triages(&project), &json!(args))
                .await
        }
        .await;
        view_result(&reads.0, &parts, result)
    })
    .await
}

fn queryless_bearer(
    parts: &axum::http::request::Parts,
) -> Result<&str, checklist_store_core::AuthError> {
    checklist_api::base::target::require_queryless(&parts.uri, Error::InvalidInput)?;
    bearer(&parts.headers)
}

pub(crate) async fn health(
    State(reads): State<Reads>,
    Path((project, task)): Path<(String, String)>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = match queryless_bearer(&parts)
        .and_then(|access| ActivityAuthority::new(reads.0.config().identity.clone(), access))
    {
        Ok(auth) => {
            checklist_store_runtime::activity::health_get(
                &reads.0.config().store,
                &auth,
                &checklist_store_runtime::production::Health,
                &project,
                &task,
            )
            .await
        }
        Err(error) => Err(error.into()),
    };
    view_result(&reads.0, &parts, result)
}

fn view_result(
    core: &checklist_api_registry_core::RegistryCore,
    parts: &axum::http::request::Parts,
    result: Result<checklist_store_projects::ResourceView, checklist_store_projects::ReadError>,
) -> Response {
    match result {
        Ok(view) => core.view(&parts.extensions, &parts.headers, view),
        Err(error) => core.refused_read(&parts.extensions, error),
    }
}

pub(crate) async fn backup_receipt(
    State(reads): State<Reads>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = match queryless_bearer(&parts) {
        Ok(access) => checklist_api::backup_records::receipt(reads.0.backups(), access, &id).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(data) => reads
            .0
            .json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => reads.0.reject(&parts.extensions, error),
    }
}

#[cfg(test)]
mod tests {
    use super::finalize_events_response;
    use axum::{
        http::{HeaderValue, StatusCode, header},
        response::{IntoResponse, Response},
    };

    #[test]
    fn events_route_preserves_sse_no_transform_and_sets_no_store_when_missing() {
        let mut sse = Response::new(axum::body::Body::empty());
        checklist_api::activity::set_sse_transport_headers(sse.headers_mut());
        let finalized = finalize_events_response(sse);
        assert_eq!(
            finalized.headers().get(header::CACHE_CONTROL),
            Some(&HeaderValue::from_static("no-store, no-transform"))
        );

        let forbidden = finalize_events_response(StatusCode::FORBIDDEN.into_response());
        assert_eq!(forbidden.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            forbidden.headers().get(header::CACHE_CONTROL),
            Some(&HeaderValue::from_static("no-store"))
        );
    }
}
