use super::*;

pub(super) async fn attachment_conditionals(fixture: &Fixture, owner: &Owner, upload: &Upload) {
    use axum::{Json, response::IntoResponse as _};
    use checklist_api::object_routes::{ATTACHMENT_METADATA_PATH, router};

    let app = router(
        owner.identity(),
        fixture.pool.clone(),
        fixture.service.clone(),
        |_, body| Json(body.clone()).into_response(),
        CURSOR_KEY,
        |_, bytes| {
            let permits = u32::try_from(bytes.max(1)).ok()?;
            std::sync::Arc::new(tokio::sync::Semaphore::new(permits as usize))
                .try_acquire_many_owned(permits)
                .ok()
        },
    );
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let id = upload.object_series_id.to_string();
    let mut url = Url::parse(&format!("http://{address}{ATTACHMENT_METADATA_PATH}")).unwrap();
    url.query_pairs_mut()
        .append_pair("project_id", &fixture.project)
        .append_pair("attachment_id", &id);
    assert_metadata_validators(fixture, owner, &client, &url, &id).await;
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

pub(super) async fn start_operation(
    fixture: &Fixture,
    owner: &str,
    operation: CommitOperation,
    proof_digest: &str,
) -> Option<checklist_object_operations::uploads::Commit> {
    let mut db = fixture.tx().await;
    let plan = fixture
        .service
        .start_commit_operation(
            &mut db,
            &fixture.project,
            &issuer(owner),
            operation,
            proof_digest,
        )
        .await
        .unwrap();
    db.commit().await.unwrap();
    plan
}

pub(super) async fn finish_operation(
    fixture: &Fixture,
    owner: &str,
    operation: CommitOperation,
    result: checklist_object_operations::uploads::CopyResult<'_>,
) {
    let mut db = fixture.tx().await;
    fixture
        .service
        .finish_commit_operation(&mut db, &fixture.project, &issuer(owner), operation, result)
        .await
        .unwrap();
    db.commit().await.unwrap();
}

pub(super) async fn assert_command(
    fixture: &Fixture,
    owner: &str,
    operation: CommitOperation,
    state: &str,
    failure: Option<&str>,
) {
    let (operation_state, command_state, semantic, result, error, upload_state, exposed):
        (String, String, bool, Option<Value>, Option<String>, String, bool) = sqlx::query_as(
        "SELECT op.state,c.state,c.semantic_committed,c.result::jsonb,e.outcome_code,u.state,
                EXISTS(SELECT FROM checklist.object_references r WHERE r.object_id=u.object_id AND r.active)
         FROM checklist.operations op JOIN checklist.commands c USING(principal,command_id)
         JOIN checklist.uploads u ON u.id=$3
         LEFT JOIN checklist.commands e ON e.principal=op.principal AND e.command_id=op.error_command_id
            AND e.receipt_kind='operation_error' AND e.state='failed' AND e.replay_until>clock_timestamp()
         WHERE op.id=$1 AND op.principal=$2",
    ).bind(operation.id).bind(owner).bind(operation.upload).fetch_one(&fixture.pool).await.unwrap();
    assert_eq!(
        operation_state, state,
        "command status must reflect publication"
    );
    assert_eq!(error.as_deref(), failure);
    let succeeded = state == "succeeded";
    assert_eq!(semantic, succeeded);
    assert_eq!(exposed, succeeded);
    if succeeded {
        assert_eq!(command_state, "succeeded");
        assert_eq!(upload_state, "published");
        assert_eq!(result.unwrap()["state"], "published");
    } else {
        assert_eq!(command_state, "accepted");
        assert!(result.is_none());
    }
}

pub(super) async fn claim(fixture: &Fixture, owner: &str, upload: &Upload) -> Uuid {
    let mut db = fixture.tx().await;
    let command = Uuid::new_v4();
    let receipt = fixture
        .service
        .claim_commit(
            &mut db,
            &fixture.project,
            &issuer(owner),
            upload.upload_id,
            command,
        )
        .await
        .unwrap();
    assert_eq!(receipt.state, "copying");
    db.commit().await.unwrap();
    command
}

pub(super) async fn prepare(
    fixture: &Fixture,
    owner: &str,
    upload: &Upload,
    command: Uuid,
) -> checklist_object_operations::uploads::Commit {
    let mut db = fixture.tx().await;
    let intent = fixture
        .service
        .prepare_commit(
            &mut db,
            &fixture.project,
            &issuer(owner),
            upload.upload_id,
            command,
        )
        .await
        .unwrap();
    db.commit().await.unwrap();
    intent
}

pub(super) async fn finish(
    fixture: &Fixture,
    owner: &str,
    result: checklist_object_operations::uploads::CopyResult<'_>,
) -> Result<CommitOutcome, Error> {
    let mut db = fixture.tx().await;
    let receipt = fixture
        .service
        .finish_commit(&mut db, &fixture.project, &issuer(owner), result)
        .await?;
    db.commit().await.unwrap();
    Ok(receipt)
}

pub(super) fn published(outcome: CommitOutcome) -> Upload {
    let CommitOutcome::Published(upload) = outcome else {
        panic!("expected a published upload");
    };
    upload
}

pub(super) async fn cleanup_receipt(fixture: &Fixture, upload: Uuid) -> Option<Value> {
    sqlx::query_scalar(
        "SELECT details::jsonb FROM checklist.internal_receipts
         WHERE family='upload_cleanup' AND subject_id=$1 AND state='quarantined'",
    )
    .bind(upload.to_string())
    .fetch_optional(&fixture.pool)
    .await
    .unwrap()
}

pub(super) async fn assert_cleanup(
    fixture: &Fixture,
    upload: &Upload,
    command: Uuid,
    reason: &str,
) {
    let (upload_state, object_state, bucket, staging_key, object_key, references):
        (String, String, String, String, String, bool) = sqlx::query_as(
        "SELECT u.state, o.state, o.bucket, u.staging_key, o.object_key,
                EXISTS(SELECT FROM checklist.object_references r WHERE r.object_id=o.id AND r.active)
         FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id WHERE u.id=$1",
    )
    .bind(upload.upload_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(upload_state, "quarantined");
    assert_eq!(object_state, "quarantined");
    assert!(!references);
    assert_eq!(
        cleanup_receipt(fixture, upload.upload_id).await.unwrap(),
        serde_json::json!({
            "object_id": upload.object_id, "command_id": command,
            "staging": {"bucket": bucket, "key": staging_key},
            "destination": {"bucket": bucket, "key": object_key},
            "size": upload.size, "sha256": upload.sha256, "reason": reason,
        })
    );
}

pub(super) fn grant_id(grant: &SignedTransfer) -> Uuid {
    grant.headers["x-checklist-grant"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap()
}

pub(super) async fn compare_range(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    upload: &Upload,
    shared: &Value,
) {
    let offset = shared["offset"].as_u64().unwrap();
    let length = shared["length"].as_u64().unwrap();
    let lease = fixture.lease(owner, upload, offset, length).await;
    let grant = fixture.get_handle(owner, &lease).await.unwrap();
    let response = gateway.send(Method::GET, &grant, &[]).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 12-15/16");
    let bytes = response.bytes().await.unwrap();
    assert_eq!(lease.next_offset, lease.size);
    assert_eq!(lease.sha256, upload.sha256);
    assert_eq!(
        serde_json::json!({
            "content": std::str::from_utf8(&bytes).unwrap(), "size": lease.size, "offset": lease.offset,
            "length": lease.length, "eof": lease.eof, "sha256": lease.sha256,
            "chunk_sha256": Digest::hash(&bytes).to_string()
        }),
        shared["expected"]
    );
    assert_released_range_refused(fixture, gateway, owner, &lease, &grant).await;
    assert_cleaned_original_refused(fixture, owner, upload, (offset, length), shared).await;
}

pub(super) async fn agent_range(
    fixture: &Fixture,
    gateway: &Gateway,
    upload: &Upload,
    bytes: &[u8],
) {
    let (reader, workspace) = fixture.brokered_reader().await;
    let worker = Issuer {
        id: &reader,
        owner: false,
        capability: "attachment_read",
        write: false,
    };
    let (lease, signed) = signed_agent_range(fixture, upload, &worker).await;
    assert_eq!(signed.headers["range"], "bytes=0-15");
    let response = gateway.send(Method::GET, &signed, &[]).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.bytes().await.unwrap().as_ref(), bytes);
    fixture.wait_finished().await;
    revoke_agent_range(fixture, gateway, &worker, &lease, &signed, &workspace).await;
    println!(
        "4A broker-bound agent full-file request uses one range; revoked workspace capability blocks mint and edge"
    );
}

pub(super) async fn exercise_hold(fixture: &Fixture, owner: &str, upload: &Upload) {
    let lease = fixture.lease(owner, upload, 0, upload.size).await;
    let signed = fixture.get_handle(owner, &lease).await.unwrap();
    let (upstream, resume, task) = stall_garage(fixture.garage).await;
    let gateway = fixture.gateway(upstream, Duration::from_secs(20)).await;
    let mut response = gateway.send(Method::GET, &signed, &[]).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let first = response.chunk().await.unwrap().unwrap();
    assert!(!first.is_empty());
    assert_active_hold_blocks_new_reads(fixture, &gateway, owner, &lease, &signed).await;
    finish_held_read(
        fixture,
        owner,
        (response, resume, task),
        first.len(),
        upload.size,
        &lease,
    )
    .await;
}

pub(super) async fn interrupted_read(fixture: &Fixture, upload: &Upload, reason: &str) {
    let owner = fixture.owner().await;
    let lease = fixture.lease(&owner, upload, 0, upload.size).await;
    let signed = fixture.get_handle(&owner, &lease).await.unwrap();
    let lifetime = if reason == "deadline" {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(10)
    };
    let (upstream, resume, task) = stall_garage(fixture.garage).await;
    let gateway = fixture.gateway(upstream, lifetime).await;
    let mut response = gateway.send(Method::GET, &signed, &[]).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert!(!response.chunk().await.unwrap().unwrap().is_empty());
    interrupt_transfer(fixture, &owner, reason, lifetime).await;
    assert_interrupted_hold(fixture, (response, resume, task), &lease, reason).await;
}

pub(super) async fn stall_garage(
    garage: SocketAddr,
) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (resume, wait) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut downstream, _) = listener.accept().await.unwrap();
        let mut upstream = TcpStream::connect(garage).await.unwrap();
        upstream
            .write_all(&read_head(&mut downstream).await)
            .await
            .unwrap();
        downstream
            .write_all(&read_head(&mut upstream).await)
            .await
            .unwrap();
        let mut first = [0; 1024];
        upstream.read_exact(&mut first).await.unwrap();
        downstream.write_all(&first).await.unwrap();
        if wait.await.is_ok() {
            let _ = tokio::io::copy(&mut upstream, &mut downstream).await;
        }
    });
    (address, resume, task)
}

async fn read_head(stream: &mut TcpStream) -> Vec<u8> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        assert!(head.len() < 8192);
        head.push(stream.read_u8().await.unwrap());
    }
    head
}

async fn assert_metadata_validators(
    fixture: &Fixture,
    owner: &Owner,
    client: &reqwest::Client,
    url: &Url,
    id: &str,
) {
    let response = send_metadata(owner, client, url, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let etag = response.headers()["etag"].to_str().unwrap();
    assert_eq!(
        send_metadata(owner, client, url, Some(etag)).await.status(),
        StatusCode::NOT_MODIFIED
    );
    sqlx::query(
        "UPDATE checklist.attachments SET revision=revision+1
         WHERE project_id=$1 AND id=$2",
    )
    .bind(&fixture.project)
    .bind(id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let changed = send_metadata(owner, client, url, Some("*")).await;
    assert_eq!(changed.status(), StatusCode::OK);
    assert_ne!(changed.headers()["etag"], etag);
    assert_eq!(
        send_metadata(owner, client, url, Some(etag)).await.status(),
        StatusCode::OK
    );
    let current = changed.headers()["etag"].to_str().unwrap();
    assert_eq!(
        send_metadata(owner, client, url, Some(current))
            .await
            .status(),
        StatusCode::NOT_MODIFIED
    );
    assert_rotated_grant_changes_validator(fixture, owner, client, url, current).await;
}

async fn assert_cleaned_original_refused(
    fixture: &Fixture,
    owner: &str,
    upload: &Upload,
    range: (u64, u64),
    shared: &Value,
) {
    let (offset, length) = range;
    for availability in ["original_cleaned", "available"] {
        sqlx::query(
            "UPDATE checklist.attachments SET availability=$1 WHERE project_id=$2 AND id=$3",
        )
        .bind(availability)
        .bind(&fixture.project)
        .bind(upload.object_series_id.to_string())
        .execute(&fixture.pool)
        .await
        .unwrap();
        if availability == "original_cleaned" {
            let mut db = fixture.tx().await;
            let error = fixture
                .service
                .lease(
                    &mut db,
                    &fixture.project,
                    &issuer(owner),
                    &Read {
                        attachment_id: upload.object_series_id.to_string(),
                        representation: Representation::Original,
                        object_version: None,
                        offset: Some(offset),
                        length: Some(length),
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(error.code(), shared["cleaned_code"].as_str().unwrap());
            db.rollback().await.unwrap();
        }
    }
}

async fn signed_agent_range(
    fixture: &Fixture,
    upload: &Upload,
    worker: &Issuer<'_>,
) -> (Lease, SignedTransfer) {
    let mut db = fixture.tx().await;
    let lease = fixture
        .service
        .lease(
            &mut db,
            &fixture.project,
            worker,
            &Read {
                attachment_id: upload.object_series_id.to_string(),
                representation: Representation::Original,
                object_version: None,
                offset: None,
                length: None,
            },
        )
        .await
        .unwrap();
    let (signed, _) = fixture
        .service
        .read_handle(&mut db, &fixture.project, worker, &lease)
        .await
        .unwrap()
        .unwrap();
    db.commit().await.unwrap();
    (lease, signed)
}

async fn assert_active_hold_blocks_new_reads(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    lease: &Lease,
    signed: &SignedTransfer,
) {
    assert_eq!(fixture.release(owner, lease).await, "active");
    assert!(fixture.get_handle(owner, lease).await.is_none());
    assert_eq!(
        gateway.send(Method::GET, signed, &[]).await.status(),
        StatusCode::FORBIDDEN
    );
}

async fn interrupt_transfer(fixture: &Fixture, owner: &str, reason: &str, lifetime: Duration) {
    match reason {
        "project" => {
            sqlx::query("UPDATE checklist.project_grants SET generation=generation+1,revoked_at=clock_timestamp()
                WHERE project_id=$1 AND issuer_id=$2")
                .bind(&fixture.project).bind(owner).execute(&fixture.pool).await.unwrap();
        }
        "issuer" => {
            sqlx::query("UPDATE checklist.issuer_bindings SET generation=generation+1,revoked_at=clock_timestamp()
                WHERE id=$1").bind(owner).execute(&fixture.pool).await.unwrap();
        }
        "deadline" => sleep(lifetime + Duration::from_millis(150)).await,
        _ => unreachable!(),
    }
}

async fn assert_released_range_refused(
    fixture: &Fixture,
    gateway: &Gateway,
    owner: &str,
    lease: &Lease,
    grant: &SignedTransfer,
) {
    fixture.wait_finished().await;
    assert_eq!(fixture.release(owner, lease).await, "released");
    assert!(fixture.get_handle(owner, lease).await.is_none());
    assert_eq!(
        gateway.send(Method::GET, grant, &[]).await.status(),
        StatusCode::FORBIDDEN
    );
}

async fn revoke_agent_range(
    fixture: &Fixture,
    gateway: &Gateway,
    worker: &Issuer<'_>,
    lease: &Lease,
    signed: &SignedTransfer,
    workspace: &str,
) {
    sqlx::query("UPDATE checklist.identity_workspace_capabilities SET capabilities='[]' WHERE workspace_id=$1")
        .bind(workspace).execute(&fixture.pool).await.unwrap();
    assert_eq!(
        gateway.send(Method::GET, signed, &[]).await.status(),
        StatusCode::FORBIDDEN
    );
    let mut db = fixture.tx().await;
    assert!(matches!(
        fixture
            .service
            .read_handle(&mut db, &fixture.project, worker, lease)
            .await,
        Err(Error::Forbidden)
    ));
    db.rollback().await.unwrap();
}

async fn finish_held_read(
    fixture: &Fixture,
    owner: &str,
    read: (reqwest::Response, oneshot::Sender<()>, JoinHandle<()>),
    first_bytes: usize,
    size: u64,
    lease: &Lease,
) {
    let (response, resume, task) = read;
    resume.send(()).unwrap();
    let remaining = response.bytes().await.unwrap();
    assert_eq!(first_bytes + remaining.len(), size as usize);
    task.await.unwrap();
    fixture.wait_finished().await;
    assert_eq!(fixture.release(owner, lease).await, "released");
}

async fn assert_interrupted_hold(
    fixture: &Fixture,
    read: (reqwest::Response, oneshot::Sender<()>, JoinHandle<()>),
    lease: &Lease,
    reason: &str,
) {
    let (mut response, resume, task) = read;
    resume.send(()).unwrap();
    assert!(
        response.chunk().await.is_err(),
        "transfer continued after {reason}"
    );
    task.await.unwrap();
    fixture.wait_finished().await;
    let state: String = sqlx::query_scalar("SELECT state FROM checklist.storage_holds WHERE id=$1")
        .bind(&lease.read_hold_id)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(state, "active");
}

async fn assert_rotated_grant_changes_validator(
    fixture: &Fixture,
    owner: &Owner,
    client: &reqwest::Client,
    url: &Url,
    current: &str,
) {
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(&fixture.project)
    .bind(owner.id())
    .execute(&fixture.pool)
    .await
    .unwrap();
    let new_scope = send_metadata(owner, client, url, Some(current)).await;
    assert_eq!(new_scope.status(), StatusCode::OK);
    let new_tag = new_scope.headers()["etag"].to_str().unwrap();
    assert_ne!(new_tag, current);
    assert_eq!(
        new_tag.split_once('-').unwrap().0,
        current.split_once('-').unwrap().0
    );
}

async fn send_metadata(
    owner: &Owner,
    client: &reqwest::Client,
    url: &Url,
    validator: Option<&str>,
) -> reqwest::Response {
    let mut request = client.get(url.clone()).bearer_auth(owner.access());
    if let Some(validator) = validator {
        request = request.header("if-none-match", validator);
    }
    request.send().await.unwrap()
}
