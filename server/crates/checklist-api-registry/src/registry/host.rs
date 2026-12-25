use super::Registry;
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::Response,
};
use checklist_api::base::limits::{KIB, decoded_json_charge};
use checklist_api_base::StrictJson;
use checklist_api_registry_core::bearer;
use checklist_store_agent_service::agents::t3::METHOD;
use checklist_store_core::{AuthError, Error};
use serde_json::{Value, json};

enum Dispatch {
    Desktop(Bytes),
    Machine(Value),
}

pub(super) fn router(registry: Registry) -> Router {
    checklist_api_identity::desktop_observations::router(
        registry.core.config().identity.clone(),
        registry.core.respond(),
    )
    .route_layer(middleware::from_fn_with_state(registry, dispatch))
}

async fn dispatch(State(registry): State<Registry>, request: Request, next: Next) -> Response {
    use checklist_api_identity::t3_host::{LEASE_PATH, OBSERVATIONS_PATH};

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
        dispatch_observation(&registry, access, parts.uri.path(), input, bytes).await
    }
    .await;
    match result {
        Ok(Dispatch::Machine(data)) => registry.core.json(
            &parts.extensions,
            &json!({"data":data,"request_id":uuid::Uuid::new_v4()}),
            StatusCode::OK,
        ),
        Ok(Dispatch::Desktop(bytes)) => {
            next.run(Request::from_parts(parts, Body::from(bytes)))
                .await
        }
        Err(error) => registry.core.reject(&parts.extensions, error),
    }
}

async fn dispatch_observation(
    registry: &Registry,
    access: &str,
    path: &str,
    input: Value,
    bytes: Bytes,
) -> Result<Dispatch, AuthError> {
    use checklist_api_identity::t3_host::{LEASE_PATH, OBSERVATIONS_PATH};
    let data = match (path, input["kind"].as_str()) {
        (LEASE_PATH, Some(METHOD)) => {
            if bytes.len() > 8 * KIB {
                return Err(Error::InvalidInput.into());
            }
            registry
                .core
                .t3()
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
                .core
                .t3()
                .observe(
                    access,
                    serde_json::from_value(input).map_err(|_| Error::InvalidInput)?,
                )
                .await?
        }
        (OBSERVATIONS_PATH, _) if checklist_api::native_handoff::is_observation(&input) => {
            checklist_api::native_handoff::observe(&registry.core.config().identity, access, input)
                .await?
        }
        _ => return Ok(Dispatch::Desktop(bytes)),
    };
    Ok::<_, AuthError>(Dispatch::Machine(data))
}
