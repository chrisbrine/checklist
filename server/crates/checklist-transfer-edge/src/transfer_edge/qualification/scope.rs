use super::*;
use crate::{
    backend::AgentScope,
    transfer_edge::{Error, Request},
    versions::{Issuer, Objects, hash_text},
};
use checklist_object_operations::portable_read::PartRequest;

const PORTABLE_MANIFEST: &[u8] = b"portable manifest";
const PORTABLE_BODY: &[u8] = b"portable project part";

struct PortableExport {
    issuer: String,
    export: Uuid,
    manifest: Uuid,
    object: Uuid,
}

pub(super) async fn portable(fx: &Fixture) {
    let export = seed_portable_export(fx).await;
    let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
    let transfer = portable_transfer(fx, &buckets, &export).await;
    let edge = fx.edge(fx.garage, Duration::from_secs(30)).await;
    verify_portable_transfer(fx, &edge, &transfer, &export).await;
    let authority = Authority::connect(&fx.url, fx.server_id, fx.incarnation, None)
        .await
        .unwrap();
    let request = Request::parse(head(&transfer, "GET", "").as_bytes(), HOST).unwrap();
    let proof = PortableRead {
        authority: &authority,
        buckets: &buckets,
        request: &request,
        edge: &edge,
        transfer: &transfer,
    };
    verify_part_changes(fx, &export, &proof).await;
    verify_portable_revocation(fx, &export, &proof).await;
    println!(
        "2C signed portable part, digest/version, revocation at admission and handoff, recovery exclusion: pass"
    );
}

async fn seed_portable_export(fx: &Fixture) -> PortableExport {
    let issuer = fx.issuer().await;
    let export = Uuid::new_v4();
    let manifest = portable_part(fx, export, PORTABLE_MANIFEST).await;
    let object = portable_part(fx, export, PORTABLE_BODY).await;
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at,completed_at)
                 VALUES('fixture',1,'complete',now(),now())",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
    let scope = hash(b"portable fixtures");
    sqlx::query(
        "INSERT INTO checklist.portable_exports(id,backup_id,principal,scope_digest,incarnation,
         format_version,manifest_object,manifest_digest,published_at,project_id,issuer_id,issuer_generation,grant_generation)
         VALUES($1,'fixture',$2,$3,$4,1,$5,$6,now(),$7,$2,1,1)",
    )
    .bind(export)
    .bind(&issuer)
    .bind(scope.as_slice())
    .bind(fx.incarnation)
    .bind(manifest)
    .bind(hash(PORTABLE_MANIFEST).as_slice())
    .bind(&fx.project)
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.portable_export_items(export_id,object_id,ordinal)
         VALUES($1,$2,0),($1,$3,1)",
    )
    .bind(export)
    .bind(manifest)
    .bind(object)
    .execute(&fx.pool)
    .await
    .unwrap();
    PortableExport {
        issuer,
        export,
        manifest,
        object,
    }
}

async fn portable_transfer(
    fx: &Fixture,
    buckets: &BucketNames,
    export: &PortableExport,
) -> SignedTransfer {
    let objects = Objects::new(
        buckets.clone(),
        fx.maintenance.clone(),
        Some(fx.signer.clone()),
    );
    let mut tx = fx.pool.begin().await.unwrap();
    let transfer = objects
        .portable_read(
            &mut tx,
            &Issuer {
                id: &export.issuer,
                owner: true,
                capability: "owner",
                write: false,
            },
            &fx.project,
            &PartRequest {
                export_id: export.export,
                manifest_sha256: hash_text(&hash(PORTABLE_MANIFEST)),
                part_id: export.object,
            },
        )
        .await
        .unwrap()
        .signed;
    tx.commit().await.unwrap();
    transfer
}

async fn verify_portable_transfer(
    fx: &Fixture,
    edge: &Gateway,
    transfer: &SignedTransfer,
    export: &PortableExport,
) {
    let PortableExport { export, object, .. } = export;
    let key = Locator::new(EXPORTS, &format!("portable/{export}/{object}")).unwrap();
    let expiry = Duration::from_secs(60);
    let grant = id(transfer);
    let response = edge.get(transfer).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(&response.bytes().await.unwrap()[..], PORTABLE_BODY);
    assert!(
        fx.signer
            .sign(
                grant,
                1,
                key,
                Transfer::Get {
                    range: Some(ReadRange::new(0, 1).unwrap())
                },
                expiry
            )
            .await
            .is_err()
    );
    let recovery = Locator::new(
        "checklist-recovery",
        "system/backups/fixture/object/manifest",
    )
    .unwrap();
    assert!(
        fx.signer
            .sign(grant, 1, recovery, Transfer::Get { range: None }, expiry)
            .await
            .is_err()
    );
    fx.wait_admissions(0).await;
}

struct PortableRead<'a> {
    authority: &'a Authority,
    buckets: &'a BucketNames,
    request: &'a Request,
    edge: &'a Gateway,
    transfer: &'a SignedTransfer,
}

async fn verify_part_changes(fx: &Fixture, export: &PortableExport, proof: &PortableRead<'_>) {
    let PortableRead {
        authority,
        buckets,
        request,
        edge,
        transfer,
    } = *proof;
    let PortableExport {
        object, manifest, ..
    } = *export;
    for (label, target, version, changed_digest, original_digest) in [
        (
            "part version",
            object,
            2_i64,
            hash(PORTABLE_BODY),
            hash(PORTABLE_BODY),
        ),
        (
            "part digest",
            object,
            1,
            hash(b"different part"),
            hash(PORTABLE_BODY),
        ),
        (
            "manifest digest",
            manifest,
            1,
            hash(b"different manifest"),
            hash(PORTABLE_MANIFEST),
        ),
    ] {
        let admission = authority.admit(request, buckets).await.unwrap();
        change_portable_object(fx, target, version, &changed_digest).await;
        assert_eq!(
            edge.get(transfer).await.status(),
            StatusCode::FORBIDDEN,
            "{label}"
        );
        assert_eq!(
            authority
                .recheck(&admission, || panic!("stale part reached handoff"))
                .await,
            Err::<(), _>(Error::Forbidden),
            "{label}"
        );
        authority.end(&admission).await.unwrap();
        change_portable_object(fx, target, 1, &original_digest).await;
    }
}

async fn verify_portable_revocation(
    fx: &Fixture,
    fixture: &PortableExport,
    proof: &PortableRead<'_>,
) {
    verify_export_revocation(fx, fixture.export, proof).await;
    verify_export_grant_revocation(fx, &fixture.issuer, proof).await;
}

async fn verify_export_revocation(fx: &Fixture, export: Uuid, proof: &PortableRead<'_>) {
    let PortableRead {
        authority,
        buckets,
        request,
        edge,
        transfer,
    } = *proof;
    let admission = authority.admit(request, buckets).await.unwrap();
    sqlx::query("UPDATE checklist.portable_exports SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(export)
        .execute(&fx.pool)
        .await
        .unwrap();
    assert_eq!(edge.get(transfer).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        authority
            .recheck(&admission, || panic!("revoked export reached handoff"))
            .await,
        Err::<(), _>(Error::Forbidden)
    );
    authority.end(&admission).await.unwrap();
    sqlx::query("UPDATE checklist.portable_exports SET revoked_at=NULL WHERE id=$1")
        .bind(export)
        .execute(&fx.pool)
        .await
        .unwrap();
}

async fn verify_export_grant_revocation(fx: &Fixture, issuer: &str, proof: &PortableRead<'_>) {
    let PortableRead {
        authority,
        buckets,
        request,
        edge,
        transfer,
    } = *proof;
    let admission = authority.admit(request, buckets).await.unwrap();
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(&fx.project).bind(issuer).execute(&fx.pool).await.unwrap();
    assert_eq!(edge.get(transfer).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        authority
            .recheck(&admission, || panic!("revoked part reached handoff"))
            .await,
        Err::<(), _>(Error::Forbidden)
    );
    authority.end(&admission).await.unwrap();
}

async fn change_portable_object(fx: &Fixture, object: Uuid, version: i64, digest: &[u8; 32]) {
    sqlx::query("UPDATE checklist.objects SET object_version=$2,sha256=$3 WHERE id=$1")
        .bind(object)
        .bind(version)
        .bind(digest.as_slice())
        .execute(&fx.pool)
        .await
        .unwrap();
}

async fn portable_part(fx: &Fixture, export: Uuid, body: &[u8]) -> Uuid {
    let part = Uuid::new_v4();
    let key = format!("portable/{export}/{part}");
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,
          bucket_role,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,'export',1,1,$2,'portable_export',$3,'fixture',$4,$5,'available',now(),now())",
    ).bind(part).bind(EXPORTS).bind(&key).bind(body.len() as i64)
        .bind(hash(body).as_slice()).execute(&fx.pool).await.unwrap();
    fx.raw_garage
        .put_object()
        .bucket(EXPORTS)
        .key(key)
        .body(body.to_vec().into())
        .send()
        .await
        .unwrap_or_else(|_| panic!("portable fixture seed PUT"));
    part
}

pub(super) async fn broker_revocation(fx: &Fixture) {
    let object = fx.object(&[13; 2048], "available").await;
    let edge = fx.edge(fx.garage, Duration::from_secs(30)).await;
    for revoke_machine in [false, true] {
        let (machine, session) = broker_session(fx).await;
        let ranged = broker_read(fx, &session, &object, Some(ReadRange::new(1, 3).unwrap())).await;
        let whole = broker_read(fx, &session, &object, None).await;
        verify_broker_range(fx, &edge, &ranged, StatusCode::PARTIAL_CONTENT, &[13; 3]).await;
        verify_broker_range(fx, &edge, &whole, StatusCode::OK, &[13; 2048]).await;
        revoke_machine_access(fx, &machine, revoke_machine).await;
        assert_eq!(edge.get(&ranged).await.status(), StatusCode::FORBIDDEN);
        assert_eq!(edge.get(&whole).await.status(), StatusCode::FORBIDDEN);
    }
    println!(
        "2C agent range and refusal after machine issuer or machine project grant revocation: pass"
    );
}

async fn broker_session(fx: &Fixture) -> (String, String) {
    let machine = Uuid::new_v4().to_string();
    let workspace = Uuid::new_v4().to_string();
    let session = Uuid::new_v4().to_string();
    let fingerprint = &[42u8; 32];
    sqlx::query(
        "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
         VALUES($1,$1,'machine',1,now()),($2,$2,'agent_session',1,now())",
    )
    .bind(&machine)
    .bind(&session)
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.identity_machines VALUES($1,'[\"codex\"]')")
        .bind(&machine)
        .execute(&fx.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.workspace_grants(id,project_id,machine_id,revision,root_ref,
         root_fingerprint,binding_scope,permission) VALUES($1,$2,$3,1,'fixture',$4,'fixture','read')",
    ).bind(&workspace).bind(&fx.project).bind(&machine).bind(fingerprint.as_slice()).execute(&fx.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
         VALUES($1,$2,1,NULL,'[\"fixture.read\"]'),($1,$3,1,$4,'[\"fixture.read\"]')",
    ).bind(&fx.project).bind(&machine).bind(&session).bind(&workspace).execute(&fx.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.identity_workspace_capabilities VALUES($1,'[\"fixture.read\"]')",
    )
    .bind(&workspace)
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.sessions(id,revision,principal,machine_id,provider,authorization_generation,state)
         VALUES($1,1,$1,$2,'codex',1,'active')",
    ).bind(&session).bind(&machine).execute(&fx.pool).await.unwrap();
    let attestation = serde_json::json!({
        "workspace_id": workspace,
        "root_ref": "fixture",
        "root_fingerprint": "2a".repeat(32),
        "binding_scope": "fixture",
        "provider": "codex",
        "roles": ["worker"],
        "capabilities": ["fixture.read"],
    });
    sqlx::query("INSERT INTO checklist.identity_broker_sessions VALUES($1,1,$2,1,1,$3)")
        .bind(&session)
        .bind(&workspace)
        .bind(attestation)
        .execute(&fx.pool)
        .await
        .unwrap();
    (machine, session)
}

async fn broker_read(fx: &Fixture, session: &str, object: &Object, range: Option<ReadRange>) -> SignedTransfer {
    let mut grant = fx.read(session, object, range, Duration::from_secs(60)).await;
    grant.binding.agent_scope = Some(AgentScope { role: "worker".into(), capability: "fixture.read".into() });
    sqlx::query("UPDATE checklist.transfer_grants SET locator=$2 WHERE id=$1")
        .bind(id(&grant)).bind(serde_json::to_value(&grant.binding).unwrap())
        .execute(&fx.pool).await.unwrap();
    grant
}

async fn verify_broker_range(fx: &Fixture, edge: &Gateway, grant: &SignedTransfer, status: StatusCode, expected: &[u8]) {
    let response = edge.get(grant).await;
    assert_eq!(response.status(), status);
    assert_eq!(&response.bytes().await.unwrap()[..], expected);
    fx.wait_admissions(0).await;
}

async fn revoke_machine_access(fx: &Fixture, machine: &str, revoke_machine: bool) {
    if revoke_machine {
        sqlx::query("UPDATE checklist.issuer_bindings SET revoked_at=now(),generation=generation+1 WHERE id=$1")
            .bind(machine).execute(&fx.pool).await.unwrap();
    } else {
        sqlx::query(
            "UPDATE checklist.project_grants SET revoked_at=now(),generation=generation+1
                     WHERE project_id=$1 AND issuer_id=$2",
        )
        .bind(&fx.project)
        .bind(machine)
        .execute(&fx.pool)
        .await
        .unwrap();
    }
}
