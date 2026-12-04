use super::super::{Registry, bearer, no_store};
use axum::{
    body::{Body, Bytes},
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use checklist_store_communication_service::communication::InboxBudget;
use checklist_store_core::Error;
use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::OwnedSemaphorePermit;

pub(in crate::registry) async fn project_inbox(
    State(registry): State<Registry>,
    Path(project): Path<String>,
    request: Request,
) -> Response {
    communication(registry, request, CommunicationRead::Inbox(Some(&project))).await
}

pub(in crate::registry) async fn all_inbox(
    State(registry): State<Registry>,
    request: Request,
) -> Response {
    communication(registry, request, CommunicationRead::Inbox(None)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeliveryQuery {
    task_id: Option<String>,
    triage_id: Option<String>,
}

pub(in crate::registry) async fn deliveries(
    State(registry): State<Registry>,
    Path((project, message)): Path<(String, String)>,
    query: Result<Query<DeliveryQuery>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let query = match super::super::reads::typed_query(query) {
        Ok(value) => value,
        Err(error) => return registry.reject(request.extensions(), error.into()),
    };

    communication(
        registry,
        request,
        CommunicationRead::Deliveries {
            project: &project,
            message: &message,
            task: query.task_id.as_deref(),
            triage: query.triage_id.as_deref(),
        },
    )
    .await
}

pub(in crate::registry) async fn human_request(
    State(registry): State<Registry>,
    Path((project, id)): Path<(String, String)>,
    request: Request,
) -> Response {
    communication(
        registry,
        request,
        CommunicationRead::Request {
            project: &project,
            request: &id,
        },
    )
    .await
}

async fn communication(
    registry: Registry,
    request: Request,
    query: CommunicationRead<'_>,
) -> Response {
    let (parts, _) = request.into_parts();
    let ext = &parts.extensions;
    let result = async {
        if matches!(
            &query,
            CommunicationRead::Inbox(_) | CommunicationRead::Request { .. }
        ) && parts.uri.query().is_some()
        {
            return Err(Error::InvalidInput.into());
        }
        registry
            .0
            .config
            .identity
            .communication_read_bounded(
                bearer(&parts.headers)?,
                query,
                Some(InboxBudget {
                    bytes: super::super::BOUNDED_RAW_BYTES - r#"{"data":}"#.len(),
                    include_text_copy: false,
                }),
            )
            .await
    }
    .await;
    match result {
        Ok(CommunicationProjection::View(view)) => registry.view(ext, &parts.headers, view),
        Ok(CommunicationProjection::Json(data)) => {
            registry.json(ext, &json!({"data":data}), StatusCode::OK)
        }
        Ok(CommunicationProjection::Raw(data)) => {
            let length = data.get().len() + 9;
            raw_response(&registry, ext, length, "application/json", || {
                format!("{{\"data\":{}}}", data.get()).into_bytes()
            })
        }
        Err(error) => registry.refused_read(ext, error),
    }
}

fn raw_response(
    registry: &Registry,
    ext: &axum::http::Extensions,
    length: usize,
    content_type: &'static str,
    encode: impl FnOnce() -> Vec<u8>,
) -> Response {
    let Some(permit) = (registry.0.reserve)(ext, length) else {
        return registry.fail(
            ext,
            StatusCode::TOO_MANY_REQUESTS,
            "PROJECTION_BUSY",
            json!({}),
        );
    };
    held_response(encode(), permit, content_type)
}

fn held_response(
    bytes: Vec<u8>,
    permit: OwnedSemaphorePermit,
    content_type: &'static str,
) -> Response {
    let mut response = Response::new(Body::from(Bytes::from_owner(super::super::HeldBytes {
        bytes,
        _permit: permit,
    })));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    no_store(&mut response);
    response
}

#[cfg(test)]
mod query_rejection_tests;
