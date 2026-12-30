//! The real server fixture requires a specific Host header. Keep that private
//! upstream behind a test-only TLS listener that accepts only loopback traffic.
use super::{ADDRESS, Fixture, mock_s3::MockS3Server};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{StatusCode, header},
    response::Response,
    routing::post,
};
use axum_server::tls_rustls::RustlsConfig;
use reqwest::Client;
use std::sync::Arc;
use tokio::{net::TcpListener, sync::watch};

const HOST: &str = "checklist.nalgrove.home.arpa";

#[derive(Clone)]
struct Upstream {
    client: Client,
    api: String,
    objects: String,
    fixture: Arc<Fixture>,
}

async fn forward(State(upstream): State<Upstream>, req: Request) -> Result<Response, StatusCode> {
    let (mut parts, body) = req.into_parts();
    let path = parts.uri.path();
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    if parts.method == axum::http::Method::PUT
        && FIRST.swap(false, std::sync::atomic::Ordering::AcqRel)
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let base = if path.starts_with("/checklist-managed/") {
        &upstream.objects
    } else {
        &upstream.api
    };
    if !path.starts_with("/checklist-managed/") {
        parts.headers.remove(header::HOST);
    }
    let body = to_bytes(body, 1024 * 1024)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let url = format!("{base}{}", parts.uri.path_and_query().unwrap());
    let res = upstream
        .client
        .request(parts.method, url)
        .headers(parts.headers)
        .body(body)
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    eprintln!("{} {path}", res.status());
    if path == "/v1/auth/owner/pair/finish" && res.status().is_success() {
        upstream.fixture.seed().await;
    }
    let mut reply = Response::builder().status(res.status());
    for key in [header::CONTENT_TYPE, header::ETAG, header::CACHE_CONTROL] {
        if let Some(value) = res.headers().get(&key) {
            reply = reply.header(key, value);
        }
    }
    super::inbox::observe(&parts.uri, &upstream.fixture);
    let bytes = res.bytes().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    Ok(reply.body(Body::from(bytes)).unwrap())
}

pub async fn serve(fixture: Arc<Fixture>, s3: &MockS3Server) {
    let api = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = api.local_addr().unwrap();
    let cert = rcgen::generate_simple_self_signed(vec![HOST.into(), "127.0.0.1".into()]).unwrap();
    let pem = cert.cert.pem();
    let tls = RustlsConfig::from_pem(
        pem.as_bytes().to_vec(),
        cert.signing_key.serialize_pem().into_bytes(),
    )
    .await
    .unwrap();
    let client = Client::builder()
        .http1_only()
        .no_proxy()
        .resolve(HOST, addr)
        .add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes()).unwrap())
        .build()
        .unwrap();
    let registry = fixture.registry(s3).await;
    let streams = registry
        .routers()
        .streams
        .layer(axum::middleware::from_fn_with_state(
            fixture.clone(),
            super::inbox::interrupt,
        ));
    let server = checklist_server::base::serve_browser_ingress_fixture(
        api,
        tls.clone(),
        registry,
        "127.0.0.78".parse().unwrap(),
        watch::channel(Some(1)).1,
        true,
    );
    tokio::spawn(server);
    let remote = Upstream {
        api: format!("https://{HOST}:{}", addr.port()),
        objects: serve_edge(&fixture, s3, &tls).await,
        client,
        fixture,
    };
    let routes = Router::new()
        .route(
            "/fixture/approve",
            post(|State(s): State<Upstream>, Json(digest)| async move {
                s.fixture.approve(digest).await
            }),
        )
        .fallback(forward)
        .with_state(remote)
        .merge(streams);
    println!("{pem}");
    axum_server::bind_rustls(ADDRESS.parse::<std::net::SocketAddr>().unwrap(), tls)
        .serve(routes.into_make_service())
        .await
        .unwrap();
}

async fn serve_edge(f: &Fixture, s3: &MockS3Server, tls: &RustlsConfig) -> String {
    use super::mock_s3::{EXPORTS, MANAGED};
    use checklist_object_operations::backend::BucketNames;
    use checklist_transfer_edge::transfer_edge::{Authority, Edge};
    use sqlx::ConnectOptions;
    let id = f.store.identity();
    let url = f.pool.connect_options().to_url_lossy();
    let authority = Authority::connect(url.as_str(), id.server_id, id.incarnation, None)
        .await
        .unwrap();
    let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
    let edge = Arc::new(
        Edge::new(
            authority,
            s3.addr,
            super::ORIGIN,
            buckets,
            (*tls.get_inner()).clone(),
        )
        .unwrap(),
    );
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((peer, _)) = socket.accept().await {
            edge.accept(peer);
        }
    });
    format!("https://{addr}")
}
