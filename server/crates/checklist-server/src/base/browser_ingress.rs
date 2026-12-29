use super::{
    framing::{FrameBudget, FrameKind},
    listener::TransportOutput,
    routing,
    settings::{Profile, Settings},
};
use axum::{
    Router,
    extract::{ConnectInfo, Request},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use checklist_api_identity::browser::{BrowserApi, Observation};
use checklist_api_registry::registry::Registry;
use std::net::IpAddr;
use std::sync::Arc;
use tokio::sync::watch;
use tower::ServiceExt;
#[derive(Clone, Copy)]
struct Bridge {
    server: IpAddr,
    gateway: IpAddr,
}
impl Bridge {
    fn verified(self, request: &Request) -> bool {
        request
            .extensions()
            .get::<ConnectInfo<TransportOutput>>()
            .and_then(|ConnectInfo(output)| output.addresses)
            .is_some_and(|(local, peer)| local.ip() == self.server && peer.ip() == self.gateway)
    }
}
struct Ingress {
    api: BrowserApi,
    owner_writes: bool,
    native: Router,
    private: Option<(Bridge, String, Router)>,
}
pub(super) fn layer(
    native: Router,
    registry: Registry,
    config: &Settings,
    wakes: watch::Receiver<Option<u64>>,
    shutdown: watch::Receiver<bool>,
    budget: FrameBudget,
) -> Router {
    let (api, events, media, media_watch) = registry.browser_api(
        &config.browser_web_origin,
        wakes.clone(),
        shutdown,
        config.browser_m4_enabled,
    );
    let private = config
        .web_server_addr
        .zip(config.web_gateway_peer)
        .map(|(server, gateway)| {
            let streams = super::browser_ingress_events::router(api.clone(), events, wakes);
            let router = routing::application_ingress(
                api.clone().reads().merge(media),
                budget.clone(),
                FrameKind::Ordinary,
            )
            .merge(routing::media_watch_ingress(media_watch, budget.clone()))
            .merge(routing::stream_ingress(streams, budget));
            let authority = config.authority.as_ref().map_or("", |s| s.0.as_str());
            (
                Bridge { server, gateway },
                authority.to_owned(),
                routing::client_egress(router),
            )
        });
    let ingress = Arc::new(Ingress {
        api,
        native: native.clone(),
        private,
        owner_writes: config.browser_m4_enabled,
    });
    Router::new()
        .fallback_service(native)
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let ingress = Arc::clone(&ingress);
            async move { ingress.dispatch(request, next).await }
        }))
}
impl Ingress {
    async fn dispatch(&self, request: Request, next: Next) -> Response {
        let (method, path) = (request.method(), request.uri().path());
        if let Some((bridge, authority, router)) = &self.private
            && bridge.verified(&request)
        {
            let observation = Observation::start(method, path);
            let response = private_request(
                &self.api,
                authority,
                router,
                &self.native,
                request,
                self.owner_writes,
            )
            .await;
            observation.record(&response);
            return response;
        }
        if self.api.has_browser_bearer(request.headers())
            && (Registry::client_protected_route(method, path)
                || checklist_api_identity::browser::owner_route(method, path))
            && let Some(denied) = self.api.reject_published_browser(request.headers()).await
        {
            return denied;
        }
        next.run(request).await
    }
}
async fn private_request(
    api: &BrowserApi,
    authority: &str,
    router: &Router,
    native: &Router,
    request: Request,
    owner_writes: bool,
) -> Response {
    if request
        .headers()
        .get(header::HOST)
        .is_none_or(|host| host.as_bytes() != authority.as_bytes())
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let method = request.method();
    let path = request.uri().path();
    let browser_allowed = Registry::browser_route_allowed(method, path);
    let owner_route =
        !browser_allowed && checklist_api_identity::browser::owner_route(method, path);
    if owner_route && !owner_writes {
        return api.reject_private_route();
    }
    if !(browser_allowed || owner_route) {
        return if Registry::browser_route_forbidden(method, path) {
            api.reject_private_route()
        } else {
            StatusCode::NOT_FOUND.into_response()
        };
    }
    if let Some(denied) = api.reject_private_native_bearer(request.headers()).await {
        return denied;
    }
    if owner_route && checklist_api_identity::browser::delegates_to_native(method, path) {
        let native = native.clone();
        return checklist_api_identity::browser::dispatch_owner_native(
            api,
            request,
            |req| async move { native.oneshot(req).await.expect("router is infallible") },
        )
        .await;
    }
    router
        .clone()
        .oneshot(request)
        .await
        .expect("router is infallible")
}
pub(super) struct BrowserWakes {
    generation: u64,
    sender: watch::Sender<Option<u64>>,
}
impl BrowserWakes {
    pub(super) fn new() -> (Self, watch::Receiver<Option<u64>>) {
        let (sender, receiver) = watch::channel(None);
        (
            Self {
                generation: 0,
                sender,
            },
            receiver,
        )
    }
    pub(super) fn connected(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.sender.send_replace(Some(self.generation));
    }
    pub(super) fn disconnected(&self) {
        self.sender.send_replace(None);
    }
    pub(super) fn authority_changed(&self) {
        self.sender.send_modify(|_| {});
    }
}
#[cfg(feature = "difftest-fixture")]
pub async fn serve_browser_ingress_fixture(
    socket: tokio::net::TcpListener,
    tls: axum_server::tls_rustls::RustlsConfig,
    registry: Registry,
    gateway: IpAddr,
    wakes: watch::Receiver<Option<u64>>,
    owner_writes: bool,
) -> std::io::Result<()> {
    let local = socket.local_addr()?;
    if !local.ip().is_loopback() || !gateway.is_loopback() || gateway == local.ip() {
        return Err(std::io::Error::other(
            "browser fixtures require distinct loopback peers",
        ));
    }
    let mut settings = Settings::default();
    settings.browser_m4_enabled = owner_writes;
    settings.web_gateway_peer = Some(gateway);
    settings.web_server_addr = Some(local.ip());
    let authority: axum::http::uri::Authority =
        format!("checklist.nalgrove.home.arpa:{}", local.port())
            .parse()
            .expect("fixture authority");
    settings.authority = Some(super::settings::AuthoritySetting(authority.clone()));
    let native = routing::client_allowlist(registry.routers().ordinary);
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let router = layer(
        native,
        registry,
        &settings,
        wakes,
        shutdown_rx,
        FrameBudget::default(),
    );
    let router = super::listener::client_connection(routing::authority_ingress(router, authority));
    let listener = super::bounded_server(
        socket,
        super::CLIENT_CONNECTIONS,
        &axum_server::Control::new(),
    );
    super::serve_client(listener, router, Some(tls)).await
}
pub(super) fn protect_client_routes(
    client_routes: Router,
    runtime: Option<&super::application::Application>,
    config: Option<&Settings>,
    budget: FrameBudget,
) -> Router {
    let mut client_routes = routing::client_egress(client_routes);
    if config.is_some_and(|settings| settings.profile == Profile::Tls) {
        client_routes = routing::client_allowlist(client_routes);
    }
    if let Some((runtime, config)) = runtime.zip(config) {
        let shutdown = super::host_hints::server_shutdown();
        runtime.registry.set_shutdown(shutdown.clone());
        client_routes = layer(
            client_routes,
            runtime.registry.clone(),
            config,
            runtime.browser_wakes.clone(),
            shutdown,
            budget,
        );
    }
    client_routes
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    impl Bridge {
        fn matches(self, local: SocketAddr, peer: SocketAddr) -> bool {
            local.ip() == self.server && peer.ip() == self.gateway
        }
    }
    #[test]
    fn private_ingress_checks_both_kernel_addresses() {
        let bridge = Bridge {
            server: "172.28.0.2".parse().unwrap(),
            gateway: "172.28.0.3".parse().unwrap(),
        };
        let local = "172.28.0.2:8443".parse().unwrap();
        let gateway = "172.28.0.3:54321".parse().unwrap();
        let other = "172.28.0.4:54321".parse().unwrap();
        assert!(bridge.matches(local, gateway));
        assert!(!bridge.matches(other, gateway));
        assert!(!bridge.matches(local, other));
        assert!(!bridge.matches(gateway, local));
    }
}
