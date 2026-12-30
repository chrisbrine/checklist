use super::{commands, harness, identity_fixture};
#[path = "selected_transfers.rs"]
mod selected_transfers;
use selected_transfers::{GarageInspection, Stop, Transfers, WAV};
#[path = "selected_cases.rs"]
mod selected_cases;
use selected_cases::{
    assert_disappearing_object, assert_epoch_trace, assert_no_inline_text,
    assert_publish_arbitrary_text, assert_publish_relinks_audio, prepare_arbitrary_text,
    preview_binary, resume_combined_capture,
};
#[path = "selected_removal.rs"]
mod selected_removal;

use checklist_domain::media_authoring::sha256;
use checklist_object_operations::{
    backend::{BucketNames, Locator, Maintenance, MaintenanceEndpoint, ObjectProof, Signer},
    reads::Read,
    uploads::{CommitOutcome, Reserve},
    versions::{Issuer, Kind, Objects},
};
use checklist_store_core::Error;
use checklist_store_media_intake::{FileVerifier, MediaFile, MediaInspection, Method};
use checklist_store_runtime::media_intake::MediaObjects;
use checklist_transfer_edge::transfer_edge::{Authority as EdgeAuthority, Edge};
use futures_util::TryStreamExt;
use harness::{Harness, User};
use identity_fixture::{Fixture, OTHER_PROJECT, OWNER_ID, PROJECT};
use object_store::{ObjectStoreExt, path::Path};
use rustls::{
    ServerConfig,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
};
use serde_json::{Map, Value, json};
use std::{future::Future, net::SocketAddr, pin::Pin, sync::Arc, time::Duration};
use uuid::Uuid;

use super::FIXTURE;
const HOST: &str = "media-intake.test";
const ORIGIN: &str = "https://media-intake.test";

fn has_selected_env() -> bool {
    if !checklist_test_pg::has_disposable_db(module_path!()) {
        return false;
    }
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        assert!(
            std::env::var_os("CHECKLIST_GATE_RUN_DIR").is_none(),
            "media_intake::selected requires CHECKLIST_TEST_S3_ADDR inside service gate"
        );
        eprintln!("media_intake::selected skipped: CHECKLIST_TEST_S3_ADDR unset");
        return false;
    }
    true
}

#[tokio::test]
async fn exact_bytes_and_removal_fences() {
    if !has_selected_env() {
        return;
    }
    tokio::time::timeout(Duration::from_secs(90), selected(false))
        .await
        .unwrap();
}

#[tokio::test]
async fn exact_movie_bytes_require_supported_local_samples() {
    if !has_selected_env() {
        return;
    }
    tokio::time::timeout(Duration::from_secs(90), selected(true))
        .await
        .unwrap();
}

async fn selected(movie_only: bool) {
    let garage = GarageFixture::new();
    let mut h = garage.harness().await;
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let text = fixture["selected_text"].as_str().unwrap();
    let (_stop_edge, client, address) = listen(&h.fixture, &garage).await;
    let verifier = Arc::new(garage.backend(&h.fixture));
    let objects = Objects::new(
        garage.buckets.clone(),
        garage.backend(&h.fixture),
        Some(garage.signer()),
    );
    let issuer = Issuer {
        id: OWNER_ID,
        owner: true,
        capability: "media_intake_preview",
        write: true,
    };
    let pool = h.fixture.pool.clone();
    let transfers = Transfers {
        pool: &pool,
        objects: &objects,
        verifier: &verifier,
        issuer: &issuer,
        client: &client,
        address,
    };
    if movie_only {
        inspect_movie_fixtures(&h, &transfers).await;
        return;
    }
    assert_epoch_trace(&h, &transfers, &fixture, text).await;
    let input = prepare_arbitrary_text(&h, &transfers).await;
    assert_no_inline_text(&h, &input).await;
    assert_publish_arbitrary_text(&h, &transfers, &garage, input).await;
    let (round, audio, intake) = preview_binary(&mut h, &transfers, &garage, &verifier, text).await;
    resume_combined_capture(&h, &intake).await;
    assert_publish_relinks_audio(&h, &round, audio).await;
    assert_disappearing_object(&h, &transfers, text).await;
    inspect_png_metadata(&h, &transfers).await;
}

struct GarageFixture {
    address: SocketAddr,
    endpoint: String,
    buckets: BucketNames,
}

impl GarageFixture {
    fn new() -> Self {
        let garage: SocketAddr = std::env::var("CHECKLIST_TEST_S3_ADDR")
            .unwrap()
            .parse()
            .unwrap();
        assert!(garage.ip().is_loopback());
        let endpoint = format!("http://{garage}");
        let buckets = BucketNames::new(constant("MANAGED"), constant("EXPORTS")).unwrap();
        Self {
            address: garage,
            endpoint,
            buckets,
        }
    }

    fn backend(&self, fixture: &Fixture) -> Maintenance {
        Maintenance::new(
            MaintenanceEndpoint {
                url: &self.endpoint,
                region: "us-east-1",
                key: constant("KEY"),
                secret: constant("SECRET"),
                ca: None,
            },
            self.buckets.clone(),
            fixture.pool.clone(),
        )
        .unwrap()
    }

    fn bucket(&self) -> checklist_object_operations::s3::Bucket {
        checklist_object_operations::s3::connect(
            &self.endpoint,
            "us-east-1",
            self.buckets.managed(),
            constant("KEY"),
            constant("SECRET"),
        )
        .unwrap()
    }

    fn signer(&self) -> Signer {
        Signer::new(
            ORIGIN,
            "us-east-1",
            constant("KEY"),
            constant("SECRET"),
            self.buckets.clone(),
        )
        .unwrap()
    }

    async fn harness(&self) -> Harness {
        Harness::new(|fixture| {
            Some(Arc::new(MediaObjects::new(
                Arc::new(self.backend(fixture)),
                self.bucket(),
                self.buckets.clone(),
                Some(self.signer()),
            )))
        })
        .await
    }
}

async fn listen(fixture: &Fixture, garage: &GarageFixture) -> (Stop, reqwest::Client, SocketAddr) {
    let cert = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
    let der = cert.cert.der().clone();
    let tls =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![der.clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der())),
            )
            .unwrap();
    let identity = fixture.store.identity();
    let database = fixture
        .pool
        .connect_options()
        .get_database()
        .unwrap()
        .to_owned();
    let mut url =
        reqwest::Url::parse(&std::env::var("CHECKLIST_TEST_DATABASE_URL").unwrap()).unwrap();
    url.set_path(&database);
    let authority =
        EdgeAuthority::connect(url.as_str(), identity.server_id, identity.incarnation, None)
            .await
            .unwrap();
    let edge = Arc::new(
        Edge::new(
            authority,
            garage.address,
            ORIGIN,
            garage.buckets.clone(),
            tls,
        )
        .unwrap(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let edge_task = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            edge.accept(socket);
        }
    });
    let stop_edge = Stop(edge_task);
    let client = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .add_root_certificate(reqwest::Certificate::from_der(&der).unwrap())
        .resolve(HOST, address)
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    (stop_edge, client, address)
}

async fn inspect_png_metadata(h: &Harness, transfers: &Transfers<'_>) {
    const COLOR_AND_TEXT: &[u8] = include_bytes!("../../fixtures/3Gb/selected-color-text.png");
    const COMPRESSED_TEXT: &[u8] =
        include_bytes!("../../fixtures/3Gb/selected-compressed-text.png");
    const OPAQUE_TEXT: &[u8] = include_bytes!("../../fixtures/3Gb/selected-opaque-text.png");
    let round = h.create_round("Selected PNG metadata").await;
    let mut sources = Vec::new();
    let mut expected = std::collections::BTreeMap::new();
    for (name, bytes) in [
        ("profile-and-text.png", COLOR_AND_TEXT),
        ("four-mebibytes-of-text.png", COMPRESSED_TEXT),
        ("opaque-text.png", OPAQUE_TEXT),
    ] {
        let id = transfers.upload(PROJECT, name, bytes).await;
        sources.push(json!({"object_id":id}));
        expected.insert(id.to_string(), sha256(bytes));
    }
    let preview = h
        .command(
            User::Owner,
            Method::Preview,
            &json!({"round_id":round["id"],"sources":sources}),
        )
        .await
        .unwrap();
    let rows = preview["rows"].as_array().unwrap();
    assert_eq!(rows.len(), expected.len());
    for row in rows {
        assert_eq!(row["status"], "valid", "{row:?}");
        assert_eq!(row["media_kind"], "image");
        assert_eq!(row["sha256"], expected[row["object_id"].as_str().unwrap()]);
    }
}

async fn inspect_movie_fixtures(h: &Harness, transfers: &Transfers<'_>) {
    const MOVIE: &[u8] = include_bytes!("../../fixtures/3Gb/selected-avc.mp4");
    let mv = |kind: &[u8; 4]| MOVIE.windows(4).position(|bytes| bytes == kind).unwrap();
    let mut empty = MOVIE.to_vec();
    let count = mv(b"stsz") + 12;
    empty[count..count + 4].copy_from_slice(&0u32.to_be_bytes());
    let mut unknown_codec = MOVIE.to_vec();
    let codec = mv(b"stsd") + 16;
    assert_eq!(&unknown_codec[codec..codec + 4], b"avc1");
    unknown_codec[codec..codec + 4].copy_from_slice(b"junk");
    let mut invalid_location = MOVIE.to_vec();
    let chunk = mv(b"stco") + 12;
    invalid_location[chunk..chunk + 4].copy_from_slice(&0u32.to_be_bytes());
    let mut sources = Vec::new();
    for (name, bytes) in [
        ("1-valid.mp4", MOVIE),
        ("2-empty.mp4", &empty),
        ("3-unknown-codec.mp4", &unknown_codec),
        ("4-bad-location.mp4", &invalid_location),
    ] {
        sources.push(json!({"object_id":transfers.upload(PROJECT, name, bytes).await}));
    }
    let round = h.create_round("Check selected video structure").await;
    let preview = h
        .command(
            User::Owner,
            Method::Preview,
            &json!({"round_id":round["id"],"sources":sources}),
        )
        .await
        .unwrap();
    let rows = preview["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["status"], "valid");
    assert_eq!(rows[0]["media_kind"], "video");
    for (row, reason) in rows[1..].iter().zip([
        "MEDIA_INVALID_MOVIE",
        "MEDIA_UNSUPPORTED_CODEC",
        "MEDIA_INVALID_MOVIE",
    ]) {
        assert_eq!(row["status"], "invalid", "{row:?}");
        assert_eq!(row["error_code"], reason);
    }
}

async fn advance_removal(h: &Harness, project: &str) {
    // 3Ha owns ticket purge. Exercise the actual shared fence rows in the same
    // atomic order used by the removal transaction, with synthetic scope only.
    let mut db = h.fixture.pool.begin().await.unwrap();
    sqlx::query("UPDATE checklist.store_removal_fence SET epoch=epoch+1")
        .execute(&mut *db)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.project_removal_fences SET epoch=epoch+1 WHERE project_id=$1")
        .bind(project)
        .execute(&mut *db)
        .await
        .unwrap();
    db.commit().await.unwrap();
}

fn constant(name: &str) -> &'static str {
    include_str!("../../../checklist-transfer-edge/src/transfer_edge/qualification/mod.rs")
        .lines()
        .find_map(|line| {
            line.strip_prefix("const ")?
                .strip_prefix(name)?
                .strip_prefix(": &str = \"")?
                .strip_suffix("\";")
        })
        .expect("public fixture constant")
}
