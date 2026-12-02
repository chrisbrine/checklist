use super::framing::{
    BudgetedOutput, FrameBudget, FrameKind, JsonFrame, check_encoding, declared_length,
};
use axum::{
    Router,
    body::{Body, Bytes, HttpBody},
    extract::Request,
    http::{StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use checklist_api::base::limits::{MAX_REQUEST_TARGET, ORDINARY_OUTPUT_BYTES};
use std::{future::poll_fn, pin::Pin, sync::Arc};
use tokio::sync::OwnedSemaphorePermit;

pub(super) fn application_ingress(router: Router, budget: FrameBudget, kind: FrameKind) -> Router {
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        admit_application(request, next, budget.clone(), kind)
    }))
}

enum Admission {
    Empty { _slot: OwnedSemaphorePermit },
    Json(Arc<JsonFrame>),
}

struct RequestBody(Arc<Admission>);

impl AsRef<[u8]> for RequestBody {
    fn as_ref(&self) -> &[u8] {
        match self.0.as_ref() {
            Admission::Empty { .. } => &[],
            Admission::Json(frame) => frame.as_bytes(),
        }
    }
}

async fn admit_application(
    request: Request,
    next: Next,
    budget: FrameBudget,
    kind: FrameKind,
) -> Response {
    if target_too_long(&request) {
        return StatusCode::URI_TOO_LONG.into_response();
    }
    if matches!(
        request.uri().path(),
        "/health/ready" | "/readyz" | "/metrics"
    ) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (mut parts, body) = request.into_parts();
    let admission = async {
        check_encoding(&parts.headers)?;
        let length = declared_length(&parts.headers)?;
        if length.unwrap_or(0) == 0 && body.is_end_stream() {
            return Ok(Admission::Empty {
                _slot: budget.admit(kind)?,
            });
        }
        let frame = Arc::new(budget.receive(&parts.headers, body, kind).await?);
        parts.extensions.insert(frame.clone());
        Ok::<_, super::framing::FrameError>(Admission::Json(frame))
    };
    let admission = match admission.await {
        Ok(admission) => Arc::new(admission),
        Err(error) => return error.status().into_response(),
    };
    parts.extensions.insert(budget);
    let body = Body::from(Bytes::from_owner(RequestBody(admission.clone())));
    let request = Request::from_parts(parts, body);
    bounded_response(next.run(request).await, admission).await
}

struct QueuedResponse {
    bytes: Bytes,
    _request: Arc<Admission>,
}

impl AsRef<[u8]> for QueuedResponse {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

async fn bounded_response(response: Response, admission: Arc<Admission>) -> Response {
    let (mut parts, mut body) = response.into_parts();
    if body.is_end_stream() {
        return Response::from_parts(parts, body);
    }
    if parts.extensions.remove::<BudgetedOutput>().is_some() {
        // The projection body owns exactly one already charged data frame.
        let Some(Ok(frame)) = poll_fn(|context| Pin::new(&mut body).poll_frame(context)).await
        else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        return match frame.into_data() {
            Ok(bytes) if body.is_end_stream() && bytes.len() <= ORDINARY_OUTPUT_BYTES => {
                queued_response(parts, bytes, admission)
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    }
    if body.size_hint().lower() > ORDINARY_OUTPUT_BYTES as u64 {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    // An application handler must reserve and encode through FrameBudget.
    // A status with an empty body needs no projection.
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

fn queued_response(
    mut parts: axum::http::response::Parts,
    bytes: Bytes,
    admission: Arc<Admission>,
) -> Response {
    parts.headers.remove(header::TRANSFER_ENCODING);
    parts.headers.remove(header::CONTENT_LENGTH);
    let bytes = Bytes::from_owner(QueuedResponse {
        bytes,
        _request: admission,
    });
    Response::from_parts(parts, Body::from(bytes))
}

pub(super) fn health_ingress(router: Router) -> Router {
    router.route_layer(middleware::from_fn(
        |request: Request, next: Next| async move {
            match check_health_request(&request) {
                Ok(()) => next.run(request).await,
                Err(status) => status.into_response(),
            }
        },
    ))
}

pub(super) fn authority_ingress(router: Router, authority: Authority) -> Router {
    router.layer(middleware::from_fn(
        move |mut request: Request, next: Next| {
            let authority = authority.clone();
            async move {
                if let Err(status) = check_authority(&request, &authority) {
                    return status.into_response();
                }
                for field in [
                    "forwarded",
                    "x-forwarded-for",
                    "x-forwarded-host",
                    "x-forwarded-port",
                    "x-forwarded-proto",
                    "x-forwarded-client-cert",
                    "x-real-ip",
                    "remote-user",
                    "remote-groups",
                    "remote-name",
                    "remote-email",
                    "x-authelia-user",
                ] {
                    request.headers_mut().remove(field);
                }
                next.run(request).await
            }
        },
    ))
}

fn check_authority(request: &Request, expected: &Authority) -> Result<(), StatusCode> {
    if target_too_long(request) {
        return Err(StatusCode::URI_TOO_LONG);
    }
    if request.uri().authority().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut hosts = request.headers().get_all(header::HOST).iter();
    if !hosts.next().is_some_and(|host| {
        host.as_bytes()
            .eq_ignore_ascii_case(expected.as_str().as_bytes())
    }) || hosts.next().is_some()
    {
        return Err(StatusCode::MISDIRECTED_REQUEST);
    }
    Ok(())
}

fn check_health_request(request: &Request) -> Result<(), StatusCode> {
    if request.uri().query().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    check_encoding(request.headers()).map_err(|error| error.status())?;
    if declared_length(request.headers())
        .map_err(|error| error.status())?
        .unwrap_or(0)
        != 0
        || request.headers().contains_key(header::TRANSFER_ENCODING)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

fn target_too_long(request: &Request) -> bool {
    request
        .uri()
        .path_and_query()
        .is_some_and(|path| path.as_str().len() > MAX_REQUEST_TARGET)
}
