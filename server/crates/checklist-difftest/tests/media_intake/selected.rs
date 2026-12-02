mod commands;
mod harness;
#[expect(
    dead_code,
    reason = "this gate uses only part of the approved shared identity fixture"
)]
#[path = "../identity/fixtures.rs"]
mod identity_fixture;

use checklist_domain::media_authoring::sha256;
use checklist_objects::{
    backend::{BucketNames, Locator, Maintenance, ObjectProof, Signer},
    transfer_edge::{Authority as EdgeAuthority, Edge},
    uploads::{CommitOutcome, Reserve},
    versions::{Issuer, Kind, Objects},
};
use checklist_store::{
    Error,
    media_intake::{FileVerifier, MediaFile, MediaInspection, MediaObjects, Method},
};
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

const FIXTURE: &str = include_str!("../../fixtures/3Gb/intake.json");
const HOST: &str = "media-intake.test";
const ORIGIN: &str = "https://media-intake.test";

#[tokio::test]
async fn exact_bytes_and_removal_fences() {
    tokio::time::timeout(Duration::from_secs(90), selected())
        .await
        .unwrap();
}

async fn selected() {
    let garage: SocketAddr = std::env::var("CHECKLIST_TEST_S3_ADDR")
        .unwrap()
        .parse()
        .unwrap();
    assert!(garage.ip().is_loopback());
    let endpoint = format!("http://{garage}");
    let buckets = BucketNames::new(constant("MANAGED"), constant("EXPORTS")).unwrap();
    let backend = |fixture: &Fixture| {
        Maintenance::new(
            &endpoint,
            "us-east-1",
            constant("KEY"),
            constant("SECRET"),
            None,
            buckets.clone(),
            fixture.pool.clone(),
        )
        .unwrap()
    };
    let bucket = || {
        checklist_objects::s3::connect(
            &endpoint,
            "us-east-1",
            buckets.managed(),
            constant("KEY"),
            constant("SECRET"),
        )
        .unwrap()
    };
    let signer = || {
        Signer::new(
            ORIGIN,
            "us-east-1",
            constant("KEY"),
            constant("SECRET"),
            buckets.clone(),
        )
        .unwrap()
    };
    let mut h = Harness::new(|fixture| {
        Some(Arc::new(MediaObjects::new(
            Arc::new(backend(fixture)),
            bucket(),
            buckets.clone(),
            Some(signer()),
        )))
    })
    .await;
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let text = fixture["selected_text"].as_str().unwrap();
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
    let identity = h.fixture.store.identity();
    let database = h
        .fixture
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
    let edge = Arc::new(Edge::new(authority, garage, ORIGIN, buckets.clone(), tls).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let edge_task = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            edge.accept(socket);
        }
    });
    let _stop_edge = Stop(edge_task);
    let client = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .add_root_certificate(reqwest::Certificate::from_der(&der).unwrap())
        .resolve(HOST, address)
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let verifier = Arc::new(backend(&h.fixture));
    let objects = Objects::new(buckets.clone(), backend(&h.fixture), Some(signer()));
    let issuer = Issuer {
        id: OWNER_ID,
        owner: true,
        capability: "media_intake_preview",
        write: true,
    };
    let owner = User::Owner;
    let transfers = Transfers {
        pool: &h.fixture.pool,
        objects: &objects,
        verifier: &verifier,
        issuer: &issuer,
        client: &client,
        address,
    };
    let mut trace = Map::new();
    let round = h.create_round("Selected file epochs").await;
    let path_input = json!({"round_id":round["id"],"sources":[{"path":"/fixture/Selected.txt"}]});
    assert_eq!(
        h.command(owner, Method::Preview, &path_input)
            .await
            .unwrap_err(),
        "INVALID_INPUT"
    );
    for (source, purge, key) in [
        (PROJECT, PROJECT, "selected_same_project"),
        (OTHER_PROJECT, OTHER_PROJECT, "selected_foreign_project"),
    ] {
        let id = transfers
            .upload(source, "Selected.txt", text.as_bytes())
            .await;
        let args = json!({"round_id":round["id"],"sources":[{"object_id":id}]});
        let proof = h.sign(owner, Method::Preview, &args).await;
        let first = h.send(owner, Method::Preview, &args, &proof).await.unwrap();
        let scope: String =
            sqlx::query_scalar("SELECT removal_scope FROM checklist.operations WHERE id=$1")
                .bind(Uuid::parse_str(first["operation_id"].as_str().unwrap()).unwrap())
                .fetch_one(&h.fixture.pool)
                .await
                .unwrap();
        let intent: Value =
            sqlx::query_scalar("SELECT intent::jsonb FROM checklist.operations WHERE id=$1")
                .bind(Uuid::parse_str(first["operation_id"].as_str().unwrap()).unwrap())
                .fetch_one(&h.fixture.pool)
                .await
                .unwrap();
        assert_eq!(intent["args"], args);
        assert!(!intent.to_string().contains(text));
        assert_eq!(scope, "store");
        let pending = h.start(owner, Method::Preview, &first).await;
        advance_removal(&h, purge).await;
        let error = h.finish(Method::Preview, pending).await.unwrap_err();
        assert!(matches!(error, Error::ResultExpired));
        trace.insert(key.into(), json!(error.code()));
        assert_eq!(
            h.send(owner, Method::Preview, &args, &proof)
                .await
                .unwrap_err(),
            "COMMAND_RESULT_EXPIRED"
        );
        let records: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.media_records WHERE family IN ('media_intake','media_intake_plan','media_intake_row')",
        ).fetch_one(&h.fixture.pool).await.unwrap();
        assert_eq!(records, 0);
    }
    let literal = json!({"round_id":round["id"],"text":text});
    let proof = h.sign(owner, Method::Preview, &literal).await;
    let first = h
        .send(owner, Method::Preview, &literal, &proof)
        .await
        .unwrap();
    let pending = h.start(owner, Method::Preview, &first).await;
    advance_removal(&h, OTHER_PROJECT).await;
    h.finish(Method::Preview, pending).await.unwrap();
    let result = h
        .send(owner, Method::Preview, &literal, &proof)
        .await
        .unwrap();
    trace.insert(
        "literal_foreign_project".into(),
        result["data"]["state"].clone(),
    );
    let separate = h.create_round("One exact selected original").await;
    let id = transfers
        .upload(PROJECT, "Selected.txt", text.as_bytes())
        .await;
    let args = json!({"round_id":separate["id"],"sources":[{"object_id":id}]});
    let intake = h.command(owner, Method::Preview, &args).await.unwrap();
    assert_eq!(intake["rows"][0]["sha256"], sha256(text.as_bytes()));
    assert_eq!(intake["rows"][0]["object_id"], id.to_string());
    let intake = h
        .command(owner, Method::Confirm, &commands::confirm(&intake))
        .await
        .unwrap();
    let captured = h
        .command(
            owner,
            Method::Capture,
            &commands::capture(&intake, intake["row_ids"].clone()),
        )
        .await
        .unwrap();
    assert_eq!(captured["state"], "captured");
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let preview = h
        .worker_round(User::Worker, separate["id"].as_str().unwrap())
        .await;
    let row = &preview["items"][0];
    let item_preview = &row["publication_preview"];
    assert_eq!(item_preview["publication_ready"], true);
    let worker_publish = json!({"round_id":preview["id"],"expected_revision":preview["revision"],
    "observed_context_token":preview["observed_context_token"],"items":[{
        "item_id":row["item_id"],"expected_revision":row["expected_revision"],
        "target_id":item_preview["target_id"],"review_basis_signature":item_preview["review_basis_signature"]
    }]});
    let result = h
        .command(User::Worker, Method::Publish, &worker_publish)
        .await
        .unwrap();
    assert_eq!(result["state"], "open");
    let raw: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.media_records WHERE family='media_candidate' AND round_id=$1",
    ).bind(separate["id"].as_str().unwrap()).fetch_one(&h.fixture.pool).await.unwrap();
    assert!(raw["slots"][0].get("text").is_none());
    assert_eq!(raw["slots"][0]["object_id"], id.to_string());
    assert_eq!(raw["slots"][0]["sha256"], sha256(text.as_bytes()));

    trace.insert(
        "selected_text_sha256".into(),
        raw["slots"][0]["sha256"].clone(),
    );
    trace.insert("selected_text_published".into(), result["state"].clone());
    assert_eq!(trace.len(), 5);
    for (key, value) in &trace {
        assert_eq!(*value, fixture["trace"][key], "{key}");
    }
    println!(
        "3Gb fence trace SHA-256 {}",
        sha256(&serde_json::to_vec(&trace).unwrap())
    );

    let extra = h
        .create_round("Verify text bytes unknown to the fixture")
        .await;
    let unknown_text = format!("Leading spaces  \r\n€ {}\r\n", Uuid::new_v4());
    let unknown = transfers
        .upload(PROJECT, "Arbitrary.MD", unknown_text.as_bytes())
        .await;
    let invalid = transfers
        .upload(PROJECT, "Invalid.txt", &[0x66, 0xff])
        .await;
    let exact = h
        .command(
            owner,
            Method::Preview,
            &json!({"round_id":extra["id"],
        "sources":[{"object_id":unknown},{"object_id":invalid}]}),
        )
        .await
        .unwrap();
    let row = exact["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["object_id"] == unknown.to_string())
        .unwrap();
    assert_eq!(row["media_kind"], "text");
    assert_eq!(row["sha256"], sha256(unknown_text.as_bytes()));
    let invalid_row = exact["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["object_id"] == invalid.to_string())
        .unwrap();
    assert_eq!(invalid_row["status"], "unsupported");
    let selected = json!([row["id"]]);
    let exact = h.command(owner, Method::Revise, &json!({"intake_id":exact["id"],
        "expected_revision":exact["revision"],"resolutions":[{"row_id":invalid_row["id"],"disposition":"skip"}]}))
        .await.unwrap();
    let lookup = json!({"intake_id":exact["id"]});
    assert_eq!(
        h.get(User::Peer, PROJECT, &lookup).await.unwrap_err(),
        "FORBIDDEN"
    );
    for (family, id) in [
        ("media_intake_row", &selected[0]),
        ("media_intake_plan", &exact["plan_id"]),
    ] {
        let mut db = h.fixture.pool.acquire().await.unwrap();
        let record = checklist_store::media_authoring::get_record(
            &mut db,
            PROJECT,
            family,
            id.as_str().unwrap(),
        )
        .await
        .unwrap();
        if family == "media_intake_plan" {
            assert!(
                record.body["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|row| row.get("text").is_none())
            );
        } else {
            assert!(record.body.get("text").is_none());
        }
    }
    let confirmed = h
        .command(owner, Method::Confirm, &commands::confirm(&exact))
        .await
        .unwrap();
    let captured = h
        .command(
            owner,
            Method::Capture,
            &commands::capture(&confirmed, selected),
        )
        .await
        .unwrap();
    assert_eq!(captured["state"], "captured");
    let preview = h
        .preview(owner, extra["id"].as_str().unwrap())
        .await
        .unwrap();
    let published = h
        .command(owner, Method::Publish, &commands::publication(&preview))
        .await
        .unwrap();
    let worker_view = h
        .worker_round(User::Worker, extra["id"].as_str().unwrap())
        .await;
    assert_eq!(worker_view["state"], "open");
    transfers
        .assert_published_text(
            &h,
            published["manifest_id"].as_str().unwrap(),
            unknown,
            unknown_text.as_bytes(),
        )
        .await;

    let binary = h.create_round("Binary and text in one exact take").await;
    let audio = transfers.upload(PROJECT, "Take 2.wav", WAV).await;
    let words = transfers
        .upload(PROJECT, "Take 10.txt", text.as_bytes())
        .await;
    let input = json!({"round_id":binary["id"],"sources":[
        {"object_id":words,"columns":{"group":"pair"}},
        {"object_id":audio,"columns":{"group":"pair"}}
    ]});
    let production_intake = h.intake.clone();
    h.intake = production_intake
        .clone()
        .with_test_file_verifier(Arc::new(GarageInspection {
            backend: verifier.clone(),
            bucket: bucket(),
            bucket_name: buckets.managed().into(),
        }));
    let binary_intake = h.command(owner, Method::Preview, &input).await.unwrap();
    h.intake = production_intake;
    assert_eq!(binary_intake["groups"].as_array().unwrap().len(), 1);
    assert_eq!(binary_intake["rows"][0]["name"], "Take 2.wav");
    assert_eq!(binary_intake["rows"][0]["media_kind"], "audio");
    let binary_intake = h
        .command(owner, Method::Confirm, &commands::confirm(&binary_intake))
        .await
        .unwrap();
    let rows = binary_intake["row_ids"].as_array().unwrap();
    let partial = h
        .command(
            owner,
            Method::Capture,
            &commands::capture(&binary_intake, json!([rows[1]])),
        )
        .await
        .unwrap();
    let revised = h.command(owner,Method::Revise,&json!({"intake_id":partial["id"],"expected_revision":partial["revision"],
        "resolutions":[{"row_id":rows[0],"disposition":"include","title":"Revised uncaptured title"}]})).await.unwrap();
    let resumed = h
        .command(owner, Method::Confirm, &commands::confirm(&revised))
        .await
        .unwrap();
    let captured = h
        .command(
            owner,
            Method::Capture,
            &commands::capture(&resumed, json!([rows[0]])),
        )
        .await
        .unwrap();
    assert_eq!(
        captured["rows"][0]["item_id"],
        captured["rows"][1]["item_id"]
    );
    assert_eq!(
        captured["rows"][0]["candidate_id"],
        captured["rows"][1]["candidate_id"]
    );
    let binary_preview = h
        .preview(owner, binary["id"].as_str().unwrap())
        .await
        .unwrap();
    let old_id = binary_preview["items"][0]["target_id"].as_str().unwrap();
    let binary_result = h
        .command(
            owner,
            Method::Publish,
            &commands::publication(&binary_preview),
        )
        .await
        .unwrap();
    assert_eq!(binary_result["state"], "open");
    let ownership: Vec<(String,bool)> = sqlx::query_as(
        "SELECT ref_id::text,active FROM checklist.object_references WHERE object_id=$1 AND ref_kind='media_item_target'",
    ).bind(audio).fetch_all(&h.fixture.pool).await.unwrap();
    assert_eq!(ownership.len(), 2);
    assert!(ownership.iter().any(|(id, active)| id == old_id && !active));
    let new_id = &ownership.iter().find(|(_, active)| *active).unwrap().0;
    let new_target: Value =
        sqlx::query_scalar("SELECT details FROM checklist.media_records WHERE id=$1")
            .bind(new_id)
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap();
    assert_eq!(new_target["published_from_target_id"], old_id);

    let changed = h.create_round("Unavailable after file preview").await;
    let known = transfers
        .upload(PROJECT, "Changed.txt", text.as_bytes())
        .await;
    let args = json!({"round_id":changed["id"],"sources":[{"object_id":known}]});
    let intake = h.command(owner, Method::Preview, &args).await.unwrap();
    let intake = h
        .command(owner, Method::Confirm, &commands::confirm(&intake))
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.objects SET state='missing' WHERE id=$1")
        .bind(known)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let result = h
        .command(
            owner,
            Method::Capture,
            &commands::capture(&intake, intake["row_ids"].clone()),
        )
        .await
        .unwrap();
    assert_eq!(result["state"], "partial");
    assert_eq!(result["rows"][0]["capture_error"]["code"], "SOURCE_CHANGED");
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

struct Transfers<'a> {
    pool: &'a sqlx::PgPool,
    objects: &'a Objects,
    verifier: &'a Maintenance,
    issuer: &'a Issuer<'a>,
    client: &'a reqwest::Client,
    address: SocketAddr,
}

impl Transfers<'_> {
    async fn upload(&self, project: &str, name: &str, bytes: &[u8]) -> Uuid {
        let Self {
            pool,
            objects,
            verifier,
            issuer,
            client,
            address,
        } = self;
        let mut db = pool.begin().await.unwrap();
        let upload = objects
            .reserve(
                &mut db,
                project,
                issuer,
                &Reserve {
                    task_id: None,
                    kind: Kind::Media,
                    object_series_id: None,
                    expected_object_id: None,
                    name: name.into(),
                    size: bytes.len() as u64,
                    sha256: sha256(bytes),
                },
            )
            .await
            .unwrap();
        db.commit().await.unwrap();
        let mut db = pool.begin().await.unwrap();
        let (handle, _) = objects
            .upload_handle(&mut db, project, issuer, upload.upload_id)
            .await
            .unwrap()
            .unwrap();
        db.commit().await.unwrap();
        let mut url = handle.url.clone();
        url.set_port(Some(address.port())).unwrap();
        let response = client
            .put(url)
            .header("host", HOST)
            .headers(handle.headers)
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap_or_else(|_| panic!("4A test transfer failed"));
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM checklist.transfer_admissions a JOIN checklist.transfer_grants g ON g.id=a.grant_id
                  WHERE g.upload_id=$1 AND a.finished_at IS NULL AND a.deadline>clock_timestamp())",
            ).bind(upload.upload_id).fetch_one(*pool).await.unwrap();
            if !active { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("both transfer hops ended before the copy claim");

        let command = Uuid::new_v4();
        let mut db = pool.begin().await.unwrap();
        objects
            .claim_commit(&mut db, project, issuer, upload.upload_id, command)
            .await
            .unwrap();
        db.commit().await.unwrap();
        let mut db = pool.begin().await.unwrap();
        let commit = objects
            .prepare_commit(&mut db, project, issuer, upload.upload_id, command)
            .await
            .unwrap();
        db.commit().await.unwrap();
        let copied = objects.copy(&commit).await.unwrap();
        assert!(copied.verified());
        let mut db = pool.begin().await.unwrap();
        let result = objects
            .finish_commit(&mut db, project, issuer, copied)
            .await
            .unwrap();
        assert!(matches!(result, CommitOutcome::Published(_)));
        db.commit().await.unwrap();

        let (bucket, key): (String, String) =
            sqlx::query_as("SELECT bucket,object_key FROM checklist.objects WHERE id=$1")
                .bind(upload.object_id)
                .fetch_one(*pool)
                .await
                .unwrap();
        assert!(key.starts_with(&format!("projects/{project}/shared/")));
        let locator = Locator::new(&bucket, &key).unwrap();
        let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
        verifier
            .verify(
                &locator,
                &ObjectProof {
                    bytes: bytes.len() as u64,
                    sha256: digest.as_ref().try_into().unwrap(),
                },
            )
            .await
            .unwrap();
        upload.object_id
    }

    async fn assert_published_text(
        &self,
        h: &Harness,
        manifest_id: &str,
        object_id: Uuid,
        expected: &[u8],
    ) {
        let mut db = h.fixture.pool.acquire().await.unwrap();
        let manifest = checklist_store::media_authoring::get_record(
            &mut db,
            PROJECT,
            "media_round_manifest",
            manifest_id,
        )
        .await
        .unwrap();
        drop(db);
        let member = &manifest.body["items"][0];
        let target_id = member["target_id"].as_str().unwrap();
        let item = h
            .read_authoring(
                User::Owner,
                checklist_store::media_authoring::Method::ItemGet,
                &json!({"round_id":manifest.body["round_id"],"item_id":member["item_id"]}),
            )
            .await;
        assert_eq!(item["target"]["id"], target_id);
        let slot = &item["candidates"][0]["slots"][0];
        assert_eq!(slot["object_id"], object_id.to_string());
        assert!(slot.get("text").is_none());
        let digest = sha256(expected);
        assert_eq!(slot["sha256"], digest);
        let original = &item["originals"][0];
        assert_eq!(original["reference_id"], object_id.to_string());
        assert_eq!(original["object_version"], slot["object_version"]);
        assert_eq!(original["availability"], "available");

        let args = json!({"project_id":PROJECT,"round_id":manifest.body["round_id"],
            "item_id":member["item_id"],"target_id":target_id,"reference_id":object_id,
            "representation":"lease","seconds":180});
        let request = |body: Value| {
            h.client
                .post(format!("{}/v1/commands/media_original_read", h.base))
                .bearer_auth(&h.fixture.owner.access_token)
                .json(&body)
        };
        let mut wrong = args.clone();
        wrong["target_id"] = json!(Uuid::new_v4());
        let response = request(wrong).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"]["code"], "MEDIA_BASIS_CHANGED");
        let response = request(args.clone()).send().await.unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let minted: Value = response.json().await.unwrap();
        let data = &minted["data"];
        assert_eq!(data["reference_id"], object_id.to_string());
        assert_eq!(data["attachment"]["object_version"], slot["object_version"]);
        assert_eq!(data["attachment"]["sha256"], digest);
        let held: Value = sqlx::query_scalar(
            "SELECT details::jsonb FROM checklist.storage_holds
            WHERE id=$1 AND project_id=$2 AND object_id=$3 AND kind='reader' AND state='active'",
        )
        .bind(data["lease_id"].as_str().unwrap())
        .bind(PROJECT)
        .bind(object_id)
        .fetch_one(&h.fixture.pool)
        .await
        .unwrap();
        assert_eq!(held["media_target_id"], target_id);
        assert_eq!(held["object_version"], slot["object_version"]);

        let transfer = &data["transfer"];
        let mut url = reqwest::Url::parse(transfer["url"].as_str().unwrap()).unwrap();
        url.set_port(Some(self.address.port())).unwrap();
        let get = || {
            let mut request = self.client.get(url.clone()).header("host", HOST);
            for (key, value) in transfer["headers"].as_object().unwrap() {
                request = request.header(key, value.as_str().unwrap());
            }
            request
        };
        let response = get()
            .send()
            .await
            .unwrap_or_else(|_| panic!("4A text read failed"));
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(response.content_length(), Some(expected.len() as u64));
        let bytes = response.bytes().await.unwrap();
        assert_eq!(bytes.as_ref(), expected);

        sqlx::query(
            "UPDATE checklist.object_references SET active=false
            WHERE project_id=$1 AND object_id=$2 AND ref_kind='media_item_target'
              AND ref_id=$3 AND representation='original'",
        )
        .bind(PROJECT)
        .bind(object_id)
        .bind(target_id)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
        let response = request(args).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::GONE);
        let response = get()
            .send()
            .await
            .unwrap_or_else(|_| panic!("4A expired grant check failed"));
        assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
    }
}

// A synthetic PCM RIFF file with two 16-bit samples.
const WAV: &[u8] = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x04\0\0\0\0\0\x01\0";

struct GarageInspection {
    backend: Arc<Maintenance>,
    bucket: checklist_objects::s3::Bucket,
    bucket_name: String,
}
impl FileVerifier for GarageInspection {
    fn classify<'a>(
        &'a self,
        file: MediaFile<'a>,
    ) -> Pin<Box<dyn Future<Output = Option<MediaInspection>> + Send + 'a>> {
        Box::pin(async move {
            let audio = file.name.ends_with(".wav") && (44..=65_536).contains(&file.size);
            if file.bucket != self.bucket_name || !(file.text_candidate() || audio) {
                return None;
            }
            let locator = Locator::new(file.bucket, file.key).ok()?;
            let mut hash = [0; 32];
            for (index, byte) in hash.iter_mut().enumerate() {
                *byte = u8::from_str_radix(file.sha256.get(2 * index..2 * index + 2)?, 16).ok()?;
            }
            self.backend
                .verify(
                    &locator,
                    &ObjectProof {
                        bytes: file.size,
                        sha256: hash,
                    },
                )
                .await
                .ok()?;
            let path = Path::parse(file.key).ok()?;
            let mut stream = self.bucket.get(&path).await.ok()?.into_stream();
            let mut bytes = Vec::new();
            while let Some(part) = stream.try_next().await.ok()? {
                if bytes.len().checked_add(part.len())? as u64 > file.size {
                    return None;
                }
                bytes.extend_from_slice(&part);
            }
            if audio
                && bytes.starts_with(b"RIFF")
                && bytes.get(8..12) == Some(b"WAVE")
                && bytes.len() as u64 == file.size
                && sha256(&bytes) == file.sha256
            {
                return Some(MediaInspection::Audio);
            }
            file.inspect_text(&bytes)
        })
    }
}

struct Stop(tokio::task::JoinHandle<()>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn constant(name: &str) -> &'static str {
    include_str!("../../../checklist-objects/src/transfer_edge/qualification/mod.rs")
        .lines()
        .find_map(|line| {
            line.strip_prefix("const ")?
                .strip_prefix(name)?
                .strip_prefix(": &str = \"")?
                .strip_suffix("\";")
        })
        .expect("public fixture constant")
}
