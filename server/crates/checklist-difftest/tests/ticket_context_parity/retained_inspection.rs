use super::{
    Client, Fixture, OTHER_PROJECT, PROJECT, StatusCode, TASK, Url, Value, json, page, seed_ticket,
    serve,
};

use crate::identity_fixture::{Key, machine_approval, native_binding};
use checklist_domain::identity::{Audience, Digest, Permission};
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    reads::{Read, Representation},
    versions::{Issuer, Objects},
};
use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_identity::Credentials;
use checklist_store_runtime::identity::{AgentAction, AgentCommand, Mutation};

const ORIGINAL: &str = "f7bb7e22-ce3c-4d2e-91d3-0208ae60b501";

#[tokio::test]
async fn historical_ticket_evidence_retains_the_exact_original_or_metadata_only() {
    let fixture = Fixture::new().await;
    seed_inspection(&fixture).await;
    let (client, url, server) = serve(&fixture).await;
    let owner = &fixture.owner.access_token;
    let history = page(&client, &url, owner, PROJECT, TASK, None).await;
    let prior = &evidence(&history, "manifest-earlier")[0];
    let raw = &manifest(&history, "manifest-earlier")["evidence"]["artifact_refs"][0];
    assert_eq!(raw["artifact_id"], "image");
    assert!(raw["object_version"].is_null());
    inspect_original(prior);
    assert_lease(&fixture, prior).await;
    let earlier = evidence(&history, "manifest-legacy");
    for artifact in earlier {
        inspect_unavailable(artifact);
    }
    assert_eq!(earlier[0]["name"], "Legacy filename.png");
    assert_eq!(earlier[0]["recorded_attachment_id"], "image");
    assert_eq!(earlier[1]["recorded_attachment_id"], "foreign-image");
    assert_eq!(earlier[2]["name"], "Digest only.png");
    assert!(earlier[2]["recorded_attachment_id"].is_null());
    let foreign = page(&client, &url, owner, OTHER_PROJECT, TASK, None).await;
    assert_eq!(foreign["collections"]["manifests"], Value::Null);
    add_competing_version(&fixture).await;
    let ambiguous = page(&client, &url, owner, PROJECT, TASK, None).await;
    inspect_unavailable(&evidence(&ambiguous, "manifest-earlier")[0]);
    sqlx::query("DELETE FROM checklist.object_references WHERE object_id='f7bb7e22-ce3c-4d2e-91d3-0208ae60b504'")
        .execute(&fixture.pool).await.unwrap();
    sqlx::query("UPDATE checklist.objects SET state='missing' WHERE id=$1::text::uuid")
        .bind(ORIGINAL)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let history = page(&client, &url, owner, PROJECT, TASK, None).await;
    inspect_unavailable(&evidence(&history, "manifest-earlier")[0]);
    server.abort();
}

#[tokio::test]
async fn owner_request_and_review_separate_prior_images_from_approval_target() {
    let fixture = Fixture::new().await;
    seed_inspection(&fixture).await;
    let (client, url, server) = serve(&fixture).await;
    let owner = &fixture.owner.access_token;
    let request_path = format!("v1/projects/{PROJECT}/requests/request");
    let (code, request) = read(&client, &url, owner, &request_path).await;
    assert_eq!(code, StatusCode::OK, "{request}");
    assert_eq!(request["form_revision"], 3);
    assert_eq!(request["inspection_targets"].as_array().unwrap().len(), 1);
    assert_eq!(request["inspection_targets"][0]["object_version"], 2);
    let prior = request["previous_inspection_targets"].as_array().unwrap();
    assert_eq!(prior.len(), 2);
    inspect_original(&prior[0]);
    inspect_unavailable(&prior[1]);
    assert_eq!(prior[0]["form_revision"], 2);

    let review_path = format!("v1/projects/{PROJECT}/review-requests/verification/context");
    let (code, review) = read(&client, &url, owner, &review_path).await;
    assert_eq!(code, StatusCode::OK, "{review}");
    assert_eq!(review["target_manifest"]["id"], "manifest-current");
    assert_eq!(review["inspection_targets"], Value::Null);
    inspect_original(&review["previous_inspection_targets"][0]);
    for path in [
        format!("v1/projects/{OTHER_PROJECT}/review-requests/verification/context"),
        format!("v1/projects/{OTHER_PROJECT}/requests/missing"),
    ] {
        assert_eq!(
            read(&client, &url, owner, &path).await.0,
            StatusCode::NOT_FOUND
        );
    }
    let mut more_forms = Vec::new();
    for revision in 3..56 {
        more_forms.push(
            json!({"form_revision":revision,"target_attachment_id":"image",
            "target_sha256":Digest::hash(b"image"),"replaced_at":"2026-12-06T00:00:00Z"}),
        );
    }
    sqlx::query(
        "UPDATE checklist.human_requests SET form_revision=56,
            details=jsonb_set(details,'{form_history}',details->'form_history' || $1::jsonb)
         WHERE project_id=$2 AND id='request'",
    )
    .bind(json!(more_forms))
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let bounded = read(&client, &url, owner, &request_path).await.1;
    let rows = bounded["previous_inspection_targets"].as_array().unwrap();
    assert_eq!(rows.len(), 50);
    assert_eq!(rows[0]["form_revision"], 55);
    assert_eq!(rows[49]["form_revision"], 6);
    assert_eq!(bounded["inspection_targets"][0]["object_version"], 2);
    server.abort();
}

async fn add_competing_version(fixture: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
            bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         SELECT 'f7bb7e22-ce3c-4d2e-91d3-0208ae60b504','f7bb7e22-ce3c-4d2e-91d3-0208ae60b504',
            project_id,ticket_id,kind,revision,object_version,bucket,object_key || '-duplicate',
            display_name,size,sha256,state,created_at,updated_at FROM checklist.objects WHERE id=$1::text::uuid",
    ).bind(ORIGINAL).execute(&fixture.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES('f7bb7e22-ce3c-4d2e-91d3-0208ae60b504','attachment','image','original',$1,$2,false)",
    ).bind(PROJECT).bind(TASK).execute(&fixture.pool).await.unwrap();
}

async fn assert_lease(fixture: &Fixture, prior: &Value) {
    let buckets = BucketNames::new("managed", "exports").unwrap();
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: "http://127.0.0.1:1",
            region: "fixture",
            key: "fixture",
            secret: "fixture",
            ca: None,
        },
        buckets.clone(),
        fixture.pool.clone(),
    )
    .unwrap();
    let signer = Signer::new(
        "https://edge.example",
        "fixture",
        "fixture",
        "fixture",
        buckets.clone(),
    )
    .unwrap();
    let objects = Objects::new(buckets, maintenance, Some(signer));
    let issuer = Issuer {
        id: super::OWNER_ID,
        owner: true,
        capability: "attachment_read",
        write: false,
    };
    let args = Read {
        attachment_id: prior["attachment_id"].as_str().unwrap().to_owned(),
        representation: Representation::Original,
        object_version: prior["object_version"].as_i64(),
        offset: None,
        length: None, stream_whole: false,
    };
    let mut db = fixture.pool.begin().await.unwrap();
    let lease = objects
        .lease(&mut db, PROJECT, &issuer, &args)
        .await
        .unwrap();
    assert_eq!(lease.object_id.to_string(), ORIGINAL);
    assert_eq!(lease.object_version, 1);
    assert_eq!(lease.sha256, prior["sha256"]);
    assert!(
        objects
            .lease(&mut db, OTHER_PROJECT, &issuer, &args)
            .await
            .is_err()
    );
    db.rollback().await.unwrap();
}

async fn read(client: &Client, url: &Url, owner: &str, path: &str) -> (StatusCode, Value) {
    let response = client
        .get(url.join(path).unwrap())
        .bearer_auth(owner)
        .send()
        .await
        .unwrap();
    let code = response.status();
    let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    let data = &body["data"];
    (code, data.get("request").unwrap_or(data).clone())
}

fn manifest<'a>(history: &'a Value, manifest: &str) -> &'a Value {
    history["collections"]["manifests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == manifest)
        .unwrap()
}

fn evidence<'a>(history: &'a Value, id: &str) -> &'a [Value] {
    manifest(history, id)["inspection_targets"]
        .as_array()
        .unwrap()
}

fn inspect_original(target: &Value) {
    assert_eq!(target["attachment_id"], "image");
    assert_eq!(target["object_version"], 1);
    assert_eq!(target["attachment_revision"], 1);
    assert_eq!(target["size"], 5);
    assert_eq!(target["name"], "Retained original.png");
    assert_eq!(target["sha256"], json!(Digest::hash(b"image")));
    assert_eq!(target["availability"], "available");
    assert_eq!(target["project_id"], PROJECT);
    assert_eq!(target["task_id"], TASK);
    assert!(target["object_id"].is_null());
}

fn inspect_unavailable(target: &Value) {
    assert_eq!(target["availability_label"], "file not retained");
    assert_eq!(target["sha256"], json!(Digest::hash(b"image")));
    assert!(target["name"].is_string());
    assert!(!target["recorded_at"].is_null());
    assert!(target["object_version"].is_null());
    assert!(target["attachment_id"].is_null());
    assert!(target["artifact_id"].is_null());
}

async fn seed_inspection(fixture: &Fixture) {
    for project in [PROJECT, OTHER_PROJECT] {
        seed_ticket(fixture, project).await;
    }
    let mut db = fixture.pool.begin().await.unwrap();
    sqlx::raw_sql(include_str!("inspection.sql"))
        .execute(&mut *db)
        .await
        .unwrap();
    let refs = json!([{"artifact_id":"image","sha256":Digest::hash(b"image")}]);
    let snapshots =
        checklist_store_projects::inspection_snapshot::capture(&mut db, PROJECT, TASK, &refs)
            .await
            .unwrap();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0]["object_version"], 1);
    assert!(
        checklist_store_projects::inspection_snapshot::capture(&mut db, OTHER_PROJECT, TASK, &refs)
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query(
        "UPDATE checklist.manifests SET details=details||jsonb_build_object('inspection_snapshots',$1::jsonb)
         WHERE project_id=$2 AND id='manifest-earlier'",
    ).bind(json!(snapshots)).bind(PROJECT).execute(&mut *db).await.unwrap();
    let old_forms = json!([
        {"form_revision":1,"target_attachment_id":"image","target_sha256":Digest::hash(b"image"),"replaced_at":"2026-12-04T00:00:00Z"},
        {"form_revision":2,"target_attachment_id":"image","target_inspection":snapshots[0],"replaced_at":"2026-12-05T00:00:00Z"}
    ]);
    sqlx::query(
        "UPDATE checklist.human_requests SET details=details||jsonb_build_object('form_history',$1::jsonb)
         WHERE project_id=$2 AND id='request'",
    ).bind(old_forms).bind(PROJECT).execute(&mut *db).await.unwrap();
    sqlx::query("UPDATE checklist.object_references SET active=(object_id<>$1::text::uuid) WHERE ref_id='image' AND project_id=$2")
        .bind(ORIGINAL).bind(PROJECT).execute(&mut *db).await.unwrap();
    sqlx::query("UPDATE checklist.attachments SET revision=2,name='Replacement.png' WHERE id='image' AND project_id=$1")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    db.commit().await.unwrap();
}

#[tokio::test]
async fn max_submission_keeps_its_stored_evidence_and_pages_every_inspection() {
    let fixture = Fixture::new().await;
    seed_inspection(&fixture).await;
    let stored = seed_large_manifest(&fixture).await;
    let (client, url, server) = serve(&fixture).await;
    let owner = &fixture.owner.access_token;
    let history = page(&client, &url, owner, PROJECT, TASK, None).await;
    let row = manifest(&history, "large");
    assert_eq!(row["evidence"], stored);
    assert!(row["inspection_targets"].is_null());
    let first = inspection_page(&client, &url, owner, PROJECT, "large", None).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    let first_cursor = first.1["next_history_cursor"].as_str().unwrap().to_owned();
    assert_every_inspection_page(&client, &url, owner, first.1).await;

    assert_eq!(
        inspection_page(
            &client,
            &url,
            owner,
            PROJECT,
            "manifest-earlier",
            Some(&first_cursor)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        inspection_page(
            &client,
            &url,
            owner,
            OTHER_PROJECT,
            "large",
            Some(&first_cursor)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    sqlx::query(
        "UPDATE checklist.manifests SET revision=revision+1 WHERE project_id=$1 AND id='large'",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        inspection_page(&client, &url, owner, PROJECT, "large", Some(&first_cursor))
            .await
            .0,
        StatusCode::CONFLICT
    );
    server.abort();
}

async fn seed_large_manifest(fixture: &Fixture) -> Value {
    let refs = vec![
        json!({"artifact_id":"image","sha256":Digest::hash(b"image"),
        "name":"A long recorded source filename for evidence.png"});
        1000
    ];
    let stored = json!({"kind":"artifact","artifact_refs":refs});
    assert!((150_000..=180_000).contains(&stored.to_string().len()));
    let digest = Digest::canonical(&stored).unwrap();
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
         SELECT project_id,'large',1,task_id,$1,1,'2026-12-07',
             jsonb_build_object('evidence',$2::jsonb,'inspection_snapshots',details->'inspection_snapshots')
         FROM checklist.manifests WHERE project_id=$3 AND task_id=$4 AND id='manifest-earlier'",
    ).bind(digest.as_bytes()).bind(&stored).bind(PROJECT).bind(TASK).execute(&fixture.pool).await.unwrap();
    stored
}

async fn assert_every_inspection_page(client: &Client, url: &Url, owner: &str, mut current: Value) {
    for offset in (0..1000).step_by(50) {
        assert_eq!(current["inspection_total"], 1000);
        assert_eq!(current["inspection_offset"], offset);
        assert_eq!(current["manifest_id"], "large");
        let targets = current["inspection_targets"].as_array().unwrap();
        assert_eq!(targets.len(), 50);
        for target in targets {
            inspect_original(target);
        }
        if offset < 950 {
            let cursor = current["next_history_cursor"].as_str().unwrap();
            let next = inspection_page(client, url, owner, PROJECT, "large", Some(cursor)).await;
            assert_eq!(next.0, StatusCode::OK, "{}", next.1);
            current = next.1;
        }
    }
    assert!(current["next_history_cursor"].is_null());
}

async fn inspection_page(
    client: &Client,
    root: &Url,
    owner: &str,
    project: &str,
    manifest: &str,
    cursor: Option<&str>,
) -> (StatusCode, Value) {
    let mut url = root
        .join(&format!("v1/projects/{project}/tickets/{TASK}/context"))
        .unwrap();
    url.query_pairs_mut()
        .append_pair("detail_level", "full")
        .append_pair("inspection_manifest_id", manifest);
    if let Some(cursor) = cursor {
        url.query_pairs_mut().append_pair("history_cursor", cursor);
    }
    let response = client.get(url).bearer_auth(owner).send().await.unwrap();
    let code = response.status();
    let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    (code, body["data"].clone())
}

#[tokio::test]
async fn worker_request_create_and_revise_freeze_each_original() {
    let fixture = Fixture::new().await;
    seed_inspection(&fixture).await;
    fixture.store.prepare_event_window().await.unwrap();
    let worker = request_worker(&fixture).await;
    select_request_original(&fixture, true).await;
    let created = request_command(&fixture, &worker, "human_request_create", json!({
        "task_id":TASK,"title":"Compare original","blocking":false,"target_attachment_id":"image",
        "questions":[{"id":"inspect","prompt":"Inspect the selected original?"}]
    })).await;
    assert_eq!(created["target_inspection"]["object_id"], ORIGINAL);
    assert_eq!(created["target_inspection"]["object_version"], 1);
    select_request_original(&fixture, false).await;
    let revised = request_command(
        &fixture,
        &worker,
        "human_request_revise",
        json!({
            "request_id":created["id"],"expected_revision":created["revision"],
            "patch":{"title":"Compare replacement"}
        }),
    )
    .await;
    assert_eq!(revised["target_inspection"]["object_version"], 2);

    let (client, url, server) = serve(&fixture).await;
    let path = format!(
        "v1/projects/{PROJECT}/requests/{}",
        revised["id"].as_str().unwrap()
    );
    let owner = &fixture.owner.access_token;
    let (status, request) = read(&client, &url, owner, &path).await;
    assert_eq!(status, StatusCode::OK, "{request}");
    assert_eq!(request["form_revision"], 2);
    let prior = &request["previous_inspection_targets"][0];
    assert_eq!(prior["attachment_id"], "image");
    assert_eq!(prior["object_version"], 1);
    assert_eq!(prior["attachment_revision"], 3);
    assert_eq!(prior["form_revision"], 1);
    assert_eq!(request["inspection_targets"][0]["object_version"], 2);
    server.abort();
}

async fn request_worker(fixture: &Fixture) -> Credentials {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    let mut binding = native_binding();
    binding.capabilities = ["human_request_create", "human_request_revise"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    approval.workspaces[0].capabilities = binding.capabilities.clone();
    let machine = fixture
        .enroll_approved_machine("retained-request-fixture", &key, approval)
        .await;
    fixture.agent(&key, &machine, &binding).await
}

async fn select_request_original(fixture: &Fixture, earlier: bool) {
    sqlx::query(
        "UPDATE checklist.object_references SET active=((object_id=$1::text::uuid)=$2)
         WHERE ref_id='image' AND project_id=$3",
    )
    .bind(ORIGINAL)
    .bind(earlier)
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.attachments SET revision=revision+1 WHERE id='image' AND project_id=$1",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

async fn request_command(
    fixture: &Fixture,
    worker: &Credentials,
    method: &'static str,
    args: Value,
) -> Value {
    let admission = fixture
        .service
        .mint(&worker.access_token, Audience::Agent)
        .await
        .unwrap();
    let id = admission.command_id.to_string();
    let receipt = fixture
        .service
        .submit_worker_communication(
            &worker.access_token,
            AgentCommand {
                project: PROJECT,
                action: AgentAction {
                    method,
                    capability: method,
                    role: "worker",
                    permission: Permission::Write,
                },
                args: &args,
                mutation: Mutation {
                    command_id: &id,
                    admission: Some(admission.proof()),
                    signature: None,
                },
            },
            Some(fixture.store.clone()),
        )
        .await
        .unwrap_or_else(|error| panic!("worker request admission failed: {error:?}"));
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) => data,
        _ => panic!("request command did not commit: {:?}", receipt.outcome),
    }
}
