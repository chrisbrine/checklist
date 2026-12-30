#[path = "source_broker.rs"]
mod broker;

use super::{Case, Credentials, Digest, Http, Uuid};
use checklist_domain::identity::{Audience, Envelope, Origin};
use checklist_object_operations::{backend::Maintenance, versions::Objects};
use checklist_store_admission::{CommandOutcome, Terminal};
use checklist_store_native::source_capture::{METHOD, PreparedRegistration};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) async fn assert_capture_refused(
    case: &Case,
    agent: &Credentials,
    project: &str,
    claim: &Value,
) {
    let admission = case
        .fixture
        .service
        .mint(&agent.access_token, Audience::Agent)
        .await
        .unwrap();
    let origin = Origin::parse("https://identity.example").unwrap();
    let identity = case.fixture.store.identity();
    let expires = (OffsetDateTime::now_utc().replace_nanosecond(0).unwrap()
        + Duration::seconds(30))
    .format(&Rfc3339)
    .unwrap();
    let report = report(case, claim);
    let envelope = Envelope {
        v: 1,
        purpose: "source_capture".into(),
        server_id: identity.server_id,
        incarnation: identity.incarnation,
        origin: origin.as_str().into(),
        issuer_id: case.machine.issuer_id.clone(),
        issuer_generation: case.machine.issuer_generation.clone(),
        challenge_id: admission.command_id.as_uuid(),
        challenge_nonce: admission.proof().strip_prefix("v1.").unwrap().into(),
        expires_at: expires.clone(),
        method: METHOD.into(),
        project_id: Some(project.into()),
        command_id: admission.command_id.as_uuid(),
        payload_sha256: Digest::canonical(&report).unwrap(),
    };
    let args = json!({"report":report,"expires_at":expires,"signature":case.key.wire_signature(&envelope)});
    let registration = PreparedRegistration::parse(
        &origin,
        &args,
        &admission.command_id.to_string(),
        Some(admission.proof()),
    )
    .unwrap()
    .bind(
        project,
        &agent.issuer_id,
        agent.issuer_generation.parse().unwrap(),
    );
    let mut db = case.fixture.pool.begin().await.unwrap();
    let result = registration.apply(&mut db).await.unwrap();
    let CommandOutcome::Complete(Terminal::Failure { code, .. }) = result.outcome else {
        panic!("Cross-project source registration was not refused");
    };
    assert_eq!(code, "STALE_CLAIM", "{project}");
}

fn report(case: &Case, claim: &Value) -> Value {
    let digest = Digest::hash(b"fixture source");
    json!({
        "task_id":claim["task"]["id"],"attempt_id":claim["id"],
        "ticket_revision":claim["task"]["revision"],"attempt_revision":claim["revision"],
        "workspace_id":case.binding.workspace_id,"root_fingerprint":case.binding.root_fingerprint,
        "object_id":Uuid::new_v4(),"object_version":1,
        "capture":{"bytes":1,"archive_sha256":digest,"sha256":digest,"base_revision":null,
                   "index_sha256":digest,"git_path":"/usr/bin/git","git_version":"git version 2.43.0",
                   "instruction_refs":[]}
    })
}

#[checklist_test_pg::pg_test]
async fn foreign_source_capture_cannot_reserve_archive_bytes() {
    use super::{Key, OTHER_PROJECT, StatusCode, work};
    use checklist_client::commands::Attestor;

    let key = Attestor::generate_key().unwrap();
    let case = Case::with_key("codex", true, true, Key::from_pkcs8(&key)).await;
    let wildcard = case.http.create_project(&case.fixture).await;
    let (objects, probes) = fixture_objects(&case).await;
    let uploads = Http::start_with_objects(&case.fixture, Some(objects)).await;
    let mut selections = Vec::new();
    for (project, workspace_id, workspace_project) in [
        (OTHER_PROJECT, "second-workspace", OTHER_PROJECT),
        (
            &wildcard,
            case.binding.workspace_id.as_str(),
            super::PROJECT,
        ),
    ] {
        let claim = work::claim(&case, project, &case.root, "source-work").await;
        let path = format!("/v1/projects/{project}/tickets/source-work?source_attempt=true");
        let (status, body) = case.http.get(&case.root, &path).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let attempt = &body["data"]["source_attempt"];
        assert_eq!(
            attempt,
            &json!({"id":claim["id"],"project_id":project,
            "workspace_id":workspace_id,"workspace_project_id":workspace_project})
        );
        assert_upload_refused(&case, &uploads, project).await;
        selections.push(
            json!({"project_id":project,"task_id":"source-work","attempt_id":claim["id"],
            "ticket_revision":claim["task"]["revision"],"attempt_revision":claim["revision"]}),
        );
    }
    broker::assert_refused(&case, Attestor::from_pkcs8(&key).unwrap(), &selections).await;
    assert_eq!(probes.load(std::sync::atomic::Ordering::SeqCst), 0);
    for project in [OTHER_PROJECT, &wildcard] {
        assert_no_archive_rows(&case, project).await;
    }
}

#[checklist_test_pg::pg_test]
async fn foreign_source_reservation_refuses_before_quota_staging_probes() {
    use super::OTHER_PROJECT;

    let case = Case::new("codex", true, true).await;
    let wildcard = case.http.create_project(&case.fixture).await;
    let (objects, probes) = fixture_objects(&case).await;
    let uploads = Http::start_with_objects(&case.fixture, Some(objects)).await;
    for project in [OTHER_PROJECT, &wildcard] {
        super::work::seed_ticket(&case, project, "source-work", "queued").await;
        assert_foreign_source_skips_quota_staging_probes(&case, &uploads, &probes, project).await;
    }
}

async fn reserve_attachment(case: &Case, http: &Http, project: &str, name: &str) -> String {
    let admission = case
        .fixture
        .service
        .mint(&case.root.access_token, Audience::Agent)
        .await
        .unwrap();
    let path = format!("/v1/projects/{project}/uploads");
    let body = json!({"task_id":"source-work","kind":"attachment","name":name,"size":1,
        "sha256":Digest::hash(name.as_bytes())});
    let (status, reply) = http
        .admitted_post(&case.root, &path, &body, &admission)
        .await;
    assert!(status.is_success(), "{project}/{name}: {reply}");
    reply["data"]["upload_id"].as_str().unwrap().to_owned()
}

async fn assert_foreign_source_skips_quota_staging_probes(
    case: &Case,
    http: &Http,
    probes: &std::sync::atomic::AtomicUsize,
    project: &str,
) {
    use std::sync::atomic::Ordering;

    let seeded_upload = reserve_attachment(case, http, project, "seed.txt").await;
    sqlx::query("UPDATE checklist.objects SET created_at=clock_timestamp() - interval '1 hour' WHERE project_id=$1")
        .bind(project)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM checklist.transfer_grants WHERE upload_id=$1::uuid")
        .bind(&seeded_upload)
        .execute(&case.fixture.pool)
        .await
        .unwrap();

    probes.store(0, Ordering::SeqCst);
    assert_upload_refused(case, http, project).await;
    assert_upload_refused_for(case, http, &case.child, project).await;
    assert_eq!(
        probes.load(Ordering::SeqCst),
        0,
        "foreign source reservation must not probe staging storage in {project}"
    );
    let state: String = sqlx::query_scalar("SELECT state FROM checklist.uploads WHERE id=$1::uuid")
        .bind(&seeded_upload)
        .fetch_one(&case.fixture.pool)
        .await
        .unwrap();
    assert_eq!(state, "reserved", "{project}");

    // Confirm the seeded candidate genuinely triggers staging probes for an in-scope reservation.
    let _ = reserve_attachment(case, http, project, "probe.txt").await;
    assert!(
        probes.load(Ordering::SeqCst) > 0,
        "seeded quota candidate in {project} should have triggered a staging probe"
    );
}

async fn assert_upload_refused(case: &Case, http: &Http, project: &str) {
    assert_upload_refused_for(case, http, &case.root, project).await;
}

async fn assert_upload_refused_for(case: &Case, http: &Http, agent: &Credentials, project: &str) {
    let admission = case
        .fixture
        .service
        .mint(&agent.access_token, Audience::Agent)
        .await
        .unwrap();
    let path = format!("/v1/projects/{project}/uploads");
    let args = json!({"task_id":"source-work","kind":"source_capture","name":"source.archive","size":1,
        "sha256":Digest::hash(b"x")});
    let (status, reply) = http.admitted_post(agent, &path, &args, &admission).await;
    assert!(status.is_client_error(), "{reply}");
    assert_eq!(
        reply["error"]["code"], "SOURCE_ATTESTATION_REFUSED",
        "{reply}"
    );
}

async fn fixture_objects(
    case: &Case,
) -> (
    (std::sync::Arc<Objects>, std::sync::Arc<Maintenance>),
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use checklist_object_operations::backend::{BucketNames, MaintenanceEndpoint, Signer};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let probes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&probes);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        }
    });
    let url = format!("http://{addr}");
    let buckets = BucketNames::new("fixture-managed", "fixture-exports").unwrap();
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: &url,
            region: "us-east-1",
            key: "fixture",
            secret: "fixture",
            ca: None,
        },
        buckets.clone(),
        case.fixture.pool.clone(),
    )
    .unwrap();
    let signer = Signer::new(
        "https://transfer.example",
        "us-east-1",
        "fixture",
        "fixture",
        buckets.clone(),
    )
    .unwrap();
    (
        (
            Arc::new(Objects::new(buckets, maintenance.clone(), Some(signer))),
            Arc::new(maintenance),
        ),
        probes,
    )
}

async fn assert_no_archive_rows(case: &Case, project: &str) {
    let rows: (i64, i64) = sqlx::query_as(
        "SELECT count(o.id),count(u.id) FROM checklist.objects o
         LEFT JOIN checklist.uploads u ON o.id=u.object_id WHERE o.project_id=$1",
    )
    .bind(project)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(rows, (0, 0), "{project}");
}
