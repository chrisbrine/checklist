use crate::Reads;
use axum::{
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::Response,
};
use checklist_api_registry_core::{BOUNDED_RAW_BYTES, RegistryCore, bearer, held_response};
use checklist_store_communication_service::communication::InboxBudget;
use checklist_store_core::Error;
use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead};
use serde::Deserialize;
use serde_json::json;

pub(crate) async fn project_inbox(
    State(reads): State<Reads>,
    Path(project): Path<String>,
    request: Request,
) -> Response {
    communication(reads, request, CommunicationRead::Inbox(Some(&project))).await
}

pub(crate) async fn all_inbox(State(reads): State<Reads>, request: Request) -> Response {
    communication(reads, request, CommunicationRead::Inbox(None)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeliveryQuery {
    task_id: Option<String>,
    triage_id: Option<String>,
}

pub(crate) async fn deliveries(
    State(reads): State<Reads>,
    Path((project, message)): Path<(String, String)>,
    query: Result<Query<DeliveryQuery>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    crate::with_query(reads, query, request, |reads, query, request| async move {
        communication(
            reads,
            request,
            CommunicationRead::Deliveries {
                project: &project,
                message: &message,
                task: query.task_id.as_deref(),
                triage: query.triage_id.as_deref(),
            },
        )
        .await
    })
    .await
}

pub(crate) async fn human_request(
    State(reads): State<Reads>,
    Path((project, id)): Path<(String, String)>,
    request: Request,
) -> Response {
    communication(
        reads,
        request,
        CommunicationRead::Request {
            project: &project,
            request: &id,
        },
    )
    .await
}

async fn communication(reads: Reads, request: Request, query: CommunicationRead<'_>) -> Response {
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
        let budget = InboxBudget {
            bytes: BOUNDED_RAW_BYTES - r#"{"data":}"#.len(),
            include_text_copy: false,
        };
        let identity = &reads.0.config().identity;
        identity
            .communication_read_bounded(bearer(&parts.headers)?, query, Some((budget, None)))
            .await
    }
    .await;
    match result {
        Ok(CommunicationProjection::View(view)) => reads.0.view(ext, &parts.headers, view),
        Ok(CommunicationProjection::Json(data)) => {
            reads.0.json(ext, &json!({"data":data}), StatusCode::OK)
        }
        Ok(CommunicationProjection::Raw(data)) => {
            let raw = data.get();
            let length = raw.len() + r#"{"data":}"#.len();
            raw_response(&reads.0, ext, length, "application/json", || {
                wrap_raw_data(raw)
            })
        }
        Err(error) => reads.0.refused_read(ext, error),
    }
}

fn wrap_raw_data(raw: &str) -> Vec<u8> {
    let length = raw.len() + r#"{"data":}"#.len();
    let mut out = String::with_capacity(length);
    out.push_str(r#"{"data":"#);
    out.push_str(raw);
    out.push('}');
    out.into_bytes()
}

fn raw_response(
    core: &RegistryCore,
    ext: &axum::http::Extensions,
    length: usize,
    content_type: &'static str,
    encode: impl FnOnce() -> Vec<u8>,
) -> Response {
    let Some(permit) = (core.reserve())(ext, length) else {
        return core.fail(
            ext,
            StatusCode::TOO_MANY_REQUESTS,
            "PROJECTION_BUSY",
            json!({}),
        );
    };
    held_response(encode(), permit, content_type)
}

#[cfg(test)]
mod capacity_tests {
    use super::wrap_raw_data;

    #[test]
    fn wrap_raw_data_allocates_exact_capacity_without_overshoot() {
        let payload = format!("[{}]", r#"{"id":"m"}"#.repeat(4096));
        let bytes = wrap_raw_data(&payload);
        let expected = payload.len() + r#"{"data":}"#.len();
        assert_eq!(bytes.len(), expected);
        assert_eq!(bytes.capacity(), expected);
        assert!(bytes.starts_with(br#"{"data":["#));
        assert!(bytes.ends_with(b"]}"));
    }
}

#[cfg(test)]
mod query_rejection_tests;
