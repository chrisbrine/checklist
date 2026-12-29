use super::Registry;
use axum::Router;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use checklist_api_base::ProjectResponse;
use checklist_api_base::headers::field;
pub use checklist_api_identity::browser::BrowserRoute;
use checklist_api_identity::browser::{BrowserApi, harden, reject};
use checklist_api_integrations::browser::{BrowserIntegrationsQuery, browser_integrations_read};
use checklist_api_integrations::registry::service_from_runtime;
use checklist_domain::identity::BrowserCapability;
use checklist_store_core::Error as StoreError;
use checklist_store_runtime::Store;
use checklist_store_runtime::identity::IdentityService;
use checklist_store_runtime::identity::browser_protocol::strong_etag;
use std::sync::Arc;

#[derive(Clone)]
struct BrowserIntegrationsState {
    api: BrowserApi,
    store: Arc<Store>,
    identity: Arc<IdentityService>,
    respond: ProjectResponse,
}

impl Registry {
    pub fn browser_route_allowed(method: &Method, path: &str) -> bool {
        BrowserRoute::recognize(method, path).is_some()
    }

    pub fn browser_route_forbidden(method: &Method, path: &str) -> bool {
        !Self::browser_route_allowed(method, path)
            && (Self::client_protected_route(method, path)
                || (*method == Method::GET && path.starts_with("/v1/projects/"))
                || (*method == Method::POST
                    && (path.starts_with("/v1/commands/")
                        || (path.starts_with("/v1/auth/")
                            && !path.starts_with("/v1/auth/browser/")))))
    }

    pub fn browser_api(
        &self,
        origin: &str,
        wakes: tokio::sync::watch::Receiver<Option<u64>>,
        shutdown: tokio::sync::watch::Receiver<bool>,
        owner_writes: bool,
    ) -> (BrowserApi, super::Events, Router, Router) {
        let config = self.core.config();
        let draft_readiness = checklist_store_owner_service::owner_inbox::DRAFT_READINESS;
        let api = BrowserApi::new(
            config.identity.clone(),
            self.core.cursor().clone(),
            self.core.respond(),
            draft_readiness,
        )
        .for_origin(origin, owner_writes);
        let objects = config
            .objects
            .as_ref()
            .map(|objects| objects.objects.clone());
        let service = checklist_store_runtime::media_intake::BrowserMedia::new(
            config.identity.access_handle(),
            objects,
            draft_readiness,
        );
        let state = BrowserIntegrationsState {
            api: api.clone(),
            store: config.store.clone(),
            identity: config.identity.clone(),
            respond: self.core.respond(),
        };
        let integrations_route = Router::new()
            .route("/v1/integrations", get(handle_browser_integrations))
            .with_state(state);
        let ordinary_extra =
            checklist_api_identity::browser_media::router(api.clone(), service.clone())
                .merge(integrations_route);
        let media_watch = checklist_api_identity::browser_media::watch_router(
            api.clone(),
            service,
            wakes,
            shutdown,
        );
        (api, self.core.events().clone(), ordinary_extra, media_watch)
    }
}

async fn handle_browser_integrations(
    State(state): State<BrowserIntegrationsState>,
    query: Result<Query<BrowserIntegrationsQuery>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let Ok(Query(q)) = query else {
        return reject(StoreError::InvalidInput.into());
    };
    let req = match state.api.reader(&parts.headers) {
        Ok(req) => req,
        Err(err) => return reject(err),
    };
    let (tx, reader) = match state
        .identity
        .browser_snapshot(&req.access, req.peer())
        .await
    {
        Ok(pair) => pair,
        Err(err) => return reject(err),
    };
    let readable: Vec<String> = reader
        .grants()
        .iter()
        .filter(|g| g.capabilities.contains(&BrowserCapability::ProjectsRead))
        .map(|g| g.project_id.clone())
        .collect();
    let binding = reader.binding(state.store.primary().identity());
    if let Err(err) = tx.commit().await {
        return reject(StoreError::from(err).into());
    }
    let svc = service_from_runtime(state.store.clone(), state.identity.clone());
    let read = match browser_integrations_read(&svc, &readable, &q, &binding).await {
        Ok(read) => read,
        Err(err) => {
            return err.into_http_response_with(Some(state.respond), Some(&parts.extensions));
        }
    };
    render_browser_integrations(&parts, state.respond, read)
}

fn render_browser_integrations(
    parts: &axum::http::request::Parts,
    respond: ProjectResponse,
    read: checklist_api_integrations::browser::BrowserIntegrationsRead,
) -> Response {
    let if_none_match = field(&parts.headers, header::IF_NONE_MATCH.as_str())
        .ok()
        .flatten()
        .filter(|v| strong_etag(v));
    let mut resp = if if_none_match == Some(read.etag.as_str()) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        match serde_json::to_value(&read.body) {
            Ok(data) => respond(&parts.extensions, &data),
            Err(_) => return reject(StoreError::Conflict.into()),
        }
    };
    if let Ok(tag) = HeaderValue::from_str(&read.etag) {
        resp.headers_mut().insert(header::ETAG, tag);
    }
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(read.cache_control),
    );
    harden(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::routes::{Access, deployment_routes};

    #[test]
    fn browser_route_table_denies_all_native_protected_pairs_except_its_exact_reads() {
        for route in deployment_routes().unwrap().into_iter().filter(|route| {
            route.access == Access::Client
                && !matches!(route.path.as_str(), "/health/live" | "/healthz")
        }) {
            let (method, path) = route.sample_request("example");
            assert_ne!(
                Registry::browser_route_allowed(&method, &path),
                Registry::browser_route_forbidden(&method, &path),
                "{} {path}",
                route.method
            );
        }
        assert!(!Registry::browser_route_allowed(
            &Method::HEAD,
            "/v1/events"
        ));
        assert!(!Registry::browser_route_allowed(
            &Method::GET,
            "/v1/projects/x%2Fy/tickets"
        ));
        let max_selector = checklist_domain::browser_selector::encode(&"a".repeat(512)).unwrap();
        let max_path = format!("/v1/projects/{max_selector}/tickets");
        assert!(Registry::browser_route_allowed(&Method::GET, &max_path));
        assert!(!Registry::browser_route_forbidden(&Method::GET, &max_path));
        let too_long = format!("/v1/projects/{max_selector}61/tickets");
        assert!(!Registry::browser_route_allowed(&Method::GET, &too_long));
        assert!(!Registry::browser_route_allowed(
            &Method::GET,
            "/v1/projects/example/tickets"
        ));
        assert!(Registry::browser_route_forbidden(
            &Method::GET,
            "/v1/projects/example/tickets"
        ));
        let raw_max = format!("/v1/projects/{}/tickets", "a".repeat(512));
        assert!(!Registry::browser_route_allowed(&Method::GET, &raw_max));
        assert!(Registry::browser_route_forbidden(&Method::GET, &raw_max));
        assert!(!Registry::browser_route_allowed(
            &Method::POST,
            "/v1/auth/browser/unknown"
        ));
        assert!(Registry::browser_route_forbidden(
            &Method::POST,
            "/v1/commands/unknown"
        ));
    }

    #[test]
    fn browser_route_table_allows_get_integrations_and_forbids_setup_check_and_webhook_routes() {
        use checklist_api_integrations::http::{
            INTEGRATION_COMMAND_ROUTES, INTEGRATION_QUERY_ROUTES, ROUTE_APP_FLOW_START,
            ROUTE_STAGE_CREDENTIAL,
        };
        assert!(Registry::browser_route_allowed(
            &Method::GET,
            "/v1/integrations"
        ));
        assert!(!Registry::browser_route_forbidden(
            &Method::GET,
            "/v1/integrations"
        ));
        let mut forbidden: Vec<(Method, &str)> = vec![
            (Method::POST, ROUTE_STAGE_CREDENTIAL),
            (Method::POST, ROUTE_APP_FLOW_START),
            (Method::POST, "/v1/integrations/webhooks/gitea/link-1"),
            (Method::GET, "/v1/queries/external_item_get"),
            (Method::POST, "/v1/commands/external_item_link"),
            (Method::POST, "/v1/commands/external_item_unlink"),
        ];
        forbidden.extend(
            INTEGRATION_QUERY_ROUTES
                .iter()
                .map(|&path| (Method::GET, path)),
        );
        forbidden.extend(
            INTEGRATION_COMMAND_ROUTES
                .iter()
                .map(|&path| (Method::POST, path)),
        );
        for (method, path) in forbidden {
            assert!(
                !Registry::browser_route_allowed(&method, path),
                "{method} {path}"
            );
            assert!(
                Registry::browser_route_forbidden(&method, path),
                "{method} {path}"
            );
        }
    }
}
