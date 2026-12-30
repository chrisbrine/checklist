use super::reader::{LOGIN, ORIGIN, Reader};
use crate::identity::{Fixture, RECOVERY_TEST_KEY};
use axum::http::StatusCode;
use checklist_api_registry::registry::ObjectServices;
use checklist_store_activity_service::events::{Wake, WakeListener};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::Value;
use std::{net::IpAddr, time::Duration};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};

const API_HOST: &str = "checklist.nalgrove.home.arpa";
const SERVER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 77));
const GATEWAY: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 78));

pub async fn body(request: RequestBuilder) -> Value {
    let response = request.send().await.unwrap();
    let status = response.status();
    let path = response.url().path().to_owned();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "{path}: {}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}

pub struct Http {
    pub gateway: Client,
    pub native: Client,
    pub url: String,
    pub endpoint: std::net::SocketAddr,
    pub certificate: String,
}

pub struct Running {
    server: JoinHandle<()>,
    wake: JoinHandle<()>,
    changes: JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.server.abort();
        self.wake.abort();
        self.changes.abort();
    }
}

impl Http {
    pub async fn start(f: &Fixture) -> (Self, Running) {
        Self::with_objects(f, None).await
    }

    pub async fn with_objects(f: &Fixture, objects: Option<ObjectServices>) -> (Self, Running) {
        Self::with_options(f, objects, false).await
    }

    pub async fn with_options(
        f: &Fixture,
        objects: Option<ObjectServices>,
        owner_writes: bool,
    ) -> (Self, Running) {
        let socket = TcpListener::bind((SERVER, 0)).await.unwrap();
        let address = socket.local_addr().unwrap();
        let certificate = rcgen::generate_simple_self_signed(vec![API_HOST.to_owned()]).unwrap();
        let pem = certificate.cert.pem();
        let key = certificate.signing_key.serialize_pem();
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
            pem.as_bytes().to_vec(),
            key.into_bytes(),
        )
        .await
        .unwrap();
        let (notify, wakes) = watch::channel(Some(1));
        let listener = WakeListener::connect_browser_pool(&f.pool).await.unwrap();
        let wake = tokio::spawn(forward_wakes(listener, notify));
        let (changed, changes_rx) = watch::channel(());
        let listener = WakeListener::connect_pool(&f.pool).await.unwrap();
        let changes = tokio::spawn(forward_changes(listener, changed));
        let registry = registry_with_wakes(f, objects, changes_rx);
        let server = tokio::spawn(async move {
            checklist_server::base::serve_browser_ingress_fixture(
                socket,
                tls,
                registry,
                GATEWAY,
                wakes,
                owner_writes,
            )
            .await
            .unwrap();
        });
        (
            Self {
                gateway: client(GATEWAY, address, &pem),
                native: client(SERVER, address, &pem),
                url: format!("https://{API_HOST}:{}", address.port()),
                endpoint: address,
                certificate: pem,
            },
            Running {
                server,
                wake,
                changes,
            },
        )
    }

    pub fn browser_request(
        &self,
        client: &Client,
        method: Method,
        path: &str,
        reader: &Reader,
    ) -> RequestBuilder {
        browser_headers(
            client.request(method, format!("{}{path}", self.url)),
            reader,
        )
    }
}

pub fn browser_headers(request: RequestBuilder, reader: &Reader) -> RequestBuilder {
    request
        .bearer_auth(&reader.credentials.access_token)
        .header("X-Checklist-Web-User", LOGIN)
        .header("X-Checklist-Web-Origin", ORIGIN)
        .header("X-Checklist-Web-Session", &reader.session)
        .header("X-Forwarded-For", GATEWAY.to_string())
}

fn client(ip: IpAddr, address: std::net::SocketAddr, pem: &str) -> Client {
    Client::builder()
        .no_proxy()
        .http1_only()
        .local_address(ip)
        .resolve(API_HOST, address)
        .add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes()).unwrap())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

async fn forward_changes(mut listener: WakeListener, changed: watch::Sender<()>) {
    while let Ok(Wake::Changes | Wake::Jobs) = listener.next().await {
        changed.send_replace(());
    }
}

async fn forward_wakes(mut listener: WakeListener, notify: watch::Sender<Option<u64>>) {
    while matches!(listener.next().await, Ok(Wake::BrowserAuthority)) {
        notify.send_modify(|_| {});
    }
    notify.send_replace(None);
}

pub fn fixture_registry(
    f: &Fixture,
    objects: Option<ObjectServices>,
) -> checklist_api_registry::registry::Registry {
    registry_with_wakes(f, objects, watch::channel(()).1)
}

fn registry_config(
    f: &Fixture,
    objects: Option<ObjectServices>,
) -> checklist_api_registry::registry::Config {
    checklist_api_registry::registry::Config {
        pool: f.pool.clone(),
        store: f.store.clone(),
        identity: f.service.clone(),
        verifier: *RECOVERY_TEST_KEY,
        cursor_key: [73; 32],
        key_version: 1,
        origin: checklist_domain::identity::Origin::parse("https://identity.example").unwrap(),
        transfer_origin: None,
        objects,
    }
}

pub fn ordinary_command_router(f: &Fixture) -> axum::Router {
    use axum::{Json, http::HeaderValue, response::IntoResponse};
    let (_, wakes) = watch::channel(());
    checklist_api_registry::registry::Registry::new(
        registry_config(f, None),
        wakes,
        |_, value| Json(value).into_response(),
        |_, raw| {
            let mut res = raw.to_owned().into_response();
            res.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            res
        },
        |_, _| None,
    )
    .routers()
    .ordinary
}

fn registry_with_wakes(
    f: &Fixture,
    objects: Option<ObjectServices>,
    wakes: watch::Receiver<()>,
) -> checklist_api_registry::registry::Registry {
    use axum::{Json, response::IntoResponse};
    use checklist_api_registry::registry::Registry;

    let config = registry_config(f, objects);
    use std::sync::{Arc, LazyLock};
    use tokio::sync::Semaphore;
    static RESERVE: LazyLock<Arc<Semaphore>> =
        LazyLock::new(|| Arc::new(Semaphore::new(checklist_api::base::limits::TRANSIENT_BYTES)));

    Registry::new(
        config,
        wakes,
        |_, value| {
            let mut response = Json(value).into_response();
            response
                .extensions_mut()
                .insert(checklist_api::base::BoundedRawOutput);
            response
        },
        |_, _| StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        |_, bytes| {
            u32::try_from(bytes)
                .ok()
                .and_then(|n| RESERVE.clone().try_acquire_many_owned(n).ok())
        },
    )
}
