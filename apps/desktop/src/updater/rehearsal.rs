//! Loopback release fixture. All signing keys are ephemeral and test-only.
use super::{
    archive,
    feed::Feed,
    manifest::Manifest,
    signature::Pins,
    stage::{Installation, Outcome},
    storage::Store,
};
use crate::platform::private::Directory;
use checklist_desktop_core::UpdateStream;
use checklist_domain::identity::Digest;
use http_body_util::Full;
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, convert::Infallible, sync::Arc};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::net::TcpListener;

type Routes = BTreeMap<String, Bytes>;

fn canonical(mut v: Value) -> Vec<u8> {
    v.sort_all_objects();
    let mut data = serde_json::to_vec(&v).unwrap();
    data.push(b'\n');
    data
}

fn encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sign(payload: &[u8]) -> (Pins, Vec<u8>) {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let public = key.public_key().as_ref();
    let sig = canonical(json!({
        "key_id":"release",
        "fingerprint":Digest::hash(public),
        "signature":encode(key.sign(payload).as_ref())
    }));
    (Pins::from([("release".to_owned(), encode(public))]), sig)
}

fn document() -> Value {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../scripts/release/test_vectors.json"
    ))
    .unwrap();
    let mut doc: Value =
        serde_json::from_str(vectors["cases"][0]["payload"].as_str().unwrap()).unwrap();
    let at = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap() - Duration::minutes(1);
    let date = at.year() * 10000 + at.month() as i32 * 100 + at.day() as i32;
    doc["stream"] = json!("nightly");
    doc["sequence"] = json!(15);
    doc["version"] = json!(format!("0.1.0-nightly.{date}.15"));
    doc["published_at"] = json!(at.format(&Rfc3339).unwrap());
    doc["expires_at"] = json!((at + Duration::days(1)).format(&Rfc3339).unwrap());
    doc
}

fn fixture(desktop: Vec<u8>, web: Vec<u8>) -> (Pins, Routes) {
    let mut doc = document();
    let mut routes = Routes::new();
    let tag = format!("nightly-{}", doc["version"].as_str().unwrap());
    for (component, target, bytes) in [
        ("desktop", archive::target().unwrap(), desktop),
        ("web-bundle", "any", web),
    ] {
        let row = &mut doc["artifacts"][component][target];
        row["sha256"] = json!(Digest::hash(&bytes));
        row["size_bytes"] = json!(bytes.len());
        let filename = row["filename"].as_str().unwrap();
        routes.insert(format!("/{tag}/{filename}"), bytes.into());
    }
    let payload = canonical(doc);
    let (pins, sig) = sign(&payload);
    let (verified, _) = Manifest::verify(
        &payload,
        &sig,
        &pins,
        UpdateStream::Nightly,
        OffsetDateTime::now_utc(),
    )
    .unwrap();
    routes.insert(format!("/{tag}/SHA256SUMS"), verified.sums().into());
    routes.insert(
        "/channel-nightly/channel-nightly.json".into(),
        payload.into(),
    );
    routes.insert(
        "/channel-nightly/channel-nightly.json.sig".into(),
        sig.into(),
    );
    (pins, routes)
}

async fn server(routes: Routes) -> (String, tokio::task::JoinHandle<()>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let routes = Arc::new(routes);
    let worker = tokio::spawn(async move {
        while let Ok((conn, _)) = listener.accept().await {
            let routes = routes.clone();
            let handle = service_fn(move |req: Request<Incoming>| {
                assert!(!req.headers().contains_key("authorization"));
                let response = match routes.get(req.uri().path()) {
                    Some(data) => Response::new(Full::new(data.clone())),
                    None => Response::builder()
                        .status(404)
                        .body(Full::new(Bytes::new()))
                        .unwrap(),
                };
                async move { Ok::<_, Infallible>(response) }
            });
            let _ = http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(conn), handle)
                .await;
        }
    });
    (url, worker)
}

fn install(pins: &Pins) -> Installation {
    let dir = Directory::open(crate::state::profile(true).unwrap()).unwrap();
    let store = Store::open(&dir.path).unwrap();
    let origin = "https://example.org";
    store
        .0
        .write("release-keys.json", &canonical(json!(pins)))
        .unwrap();
    store
        .0
        .write(
            "policy.json",
            &canonical(json!({"origin":origin,"server_schema":"070269"})),
        )
        .unwrap();
    Installation {
        store,
        origin: origin.to_owned(),
        bundle: dir.path.join("bundle"),
        pin: String::new(),
    }
}

#[tokio::test]
async fn rolling_metadata_requires_valid_detached_signature_and_versioned_sums() {
    let (pins, routes) = fixture(vec![1], vec![2]);
    let app = install(&pins);
    for corrupt in [None, Some(".sig"), Some("SHA256SUMS")] {
        let mut content = routes.clone();
        if let Some(suffix) = corrupt {
            let (_, bytes) = content
                .iter_mut()
                .find(|(name, _)| name.ends_with(suffix))
                .unwrap();
            *bytes = Bytes::from_static(b"{}\n");
        }
        let (url, server) = server(content).await;
        let feed = Feed::new(&url).unwrap();
        let result = app
            .select(
                &feed,
                &app.store.ledger().unwrap(),
                UpdateStream::Nightly,
                None,
            )
            .await;
        server.abort();
        let _ = server.await;
        assert_eq!(
            matches!(result, Ok(Outcome::Available(_))),
            corrupt.is_none()
        );
    }
}

#[cfg(target_os = "macos")]
mod mac_test;
#[cfg(not(target_os = "macos"))]
mod native_test;

// Use isolated credentials and the production sealed profile format. Release the
// real profile lock before the helper starts, as the outgoing GUI does.
fn owner_records(root: &std::path::Path) -> impl FnOnce() {
    use crate::{
        platform::key_store::Keys,
        state::{self, State},
    };
    use checklist_desktop_core::{OwnerKeyStore, RefreshCredentials};
    use checklist_domain::identity::encode_secret;
    let dir = Arc::new(Directory::open(root.to_owned()).unwrap());
    let origin = "https://example.org";
    let (keys, cipher) = Keys::open(dir.clone(), origin, true).unwrap();
    let config = state::configure(&dir, Some(origin), None).unwrap();
    let state = State::new(dir.clone(), config, cipher, dir.lock().unwrap()).unwrap();
    let token = format!(
        "owner.refresh.{}.{}",
        uuid::Uuid::new_v4(),
        encode_secret(&[17; 32])
    );
    let credentials = RefreshCredentials::new(origin, "device", &token).unwrap();
    keys.store_refresh_credentials(credentials.clone()).unwrap();
    let fingerprint = keys.public_key_fingerprint().unwrap();
    state
        .store("drafts", &json!({"field":"unsent draft"}))
        .unwrap();
    state
        .store("commands", &json!({"pending":"local action"}))
        .unwrap();
    state
        .store("binding", &json!({"device":fingerprint}))
        .unwrap();
    let before = ["drafts", "commands", "binding", "desktop.json"]
        .map(|name| (name, dir.read(name).unwrap().unwrap()));
    drop(state);
    move || {
        for (name, bytes) in before {
            assert_eq!(dir.read(name).unwrap().unwrap(), bytes);
        }
        assert_eq!(keys.public_key_fingerprint().unwrap(), fingerprint);
        #[cfg(not(target_os = "macos"))]
        let keys = Keys::open(dir, origin, true).unwrap().0;
        assert_eq!(
            keys.load_refresh_credentials(origin).unwrap(),
            Some(credentials)
        );
    }
}
