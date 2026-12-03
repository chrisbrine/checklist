use super::{Registry, bearer};
use crate::{
    base::limits::{KIB, decoded_json_charge},
    identity::StrictJson,
};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::Response,
};
use checklist_store::{Error, agents::t3::METHOD, identity::AuthError};
use serde_json::{Value, json};

enum Dispatch {
    Desktop(Bytes),
    Machine(Value),
}

pub(super) fn router(registry: Registry) -> Router {
    crate::desktop_observations::router(registry.0.config.identity.clone(), registry.0.respond)
        .route_layer(middleware::from_fn_with_state(registry, dispatch))
}

async fn dispatch(State(registry): State<Registry>, request: Request, next: Next) -> Response {
    use crate::agents::t3::{LEASE_PATH, OBSERVATIONS_PATH};

    if request.method() != Method::POST
        || !matches!(request.uri().path(), LEASE_PATH | OBSERVATIONS_PATH)
    {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let result = async {
        let access = bearer(&parts.headers)?;
        let bytes = to_bytes(body, 128 * KIB)
            .await
            .map_err(|_| Error::InvalidInput)?;
        decoded_json_charge(&bytes, 512 * KIB).map_err(|_| Error::InvalidInput)?;
        let StrictJson(input) = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
        let data = match (parts.uri.path(), input["kind"].as_str()) {
            (LEASE_PATH, Some(METHOD)) => {
                if bytes.len() > 8 * KIB {
                    return Err(Error::InvalidInput.into());
                }
                registry
                    .0
                    .t3
                    .lease(
                        access,
                        serde_json::from_value(input).map_err(|_| Error::InvalidInput)?,
                    )
                    .await?
            }
            (
                OBSERVATIONS_PATH,
                Some("t3_thread_start_authorize" | "t3_thread_start_result" | "t3_thread_verified"),
            ) => {
                if bytes.len() > 8 * KIB {
                    return Err(Error::InvalidInput.into());
                }
                registry
                    .0
                    .t3
                    .observe(
                        access,
                        serde_json::from_value(input).map_err(|_| Error::InvalidInput)?,
                    )
                    .await?
            }
            (OBSERVATIONS_PATH, _) if crate::native_handoff::is_observation(&input) => {
                crate::native_handoff::observe(&registry.0.config.identity, access, input).await?
            }
            _ => return Ok(Dispatch::Desktop(bytes)),
        };
        Ok::<_, AuthError>(Dispatch::Machine(data))
    }
    .await;
    match result {
        Ok(Dispatch::Machine(data)) => registry.json(&parts.extensions,
            &json!({"data":data,"request_id":uuid::Uuid::new_v4()}), StatusCode::OK),
        Ok(Dispatch::Desktop(bytes)) => {
            next.run(Request::from_parts(parts, Body::from(bytes)))
                .await
        }
        Err(error) => registry.reject(&parts.extensions, error),
    }
}
