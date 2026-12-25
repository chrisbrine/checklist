use super::Registry;
use axum::http::Method;
pub use checklist_api_identity::browser::BrowserRoute;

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
        owner_writes: bool,
    ) -> (
        checklist_api_identity::browser::BrowserApi,
        super::Events,
        axum::Router,
    ) {
        let config = self.core.config();
        let draft_readiness = checklist_store_owner_service::owner_inbox::DRAFT_READINESS;
        let api = checklist_api_identity::browser::BrowserApi::new(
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
        let media = checklist_api_identity::browser_media::router(api.clone(), service, wakes);
        (api, self.core.events().clone(), media)
    }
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
}
