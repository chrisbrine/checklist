use crate::identity_fixture::{Fixture, OWNER_PRINCIPAL, PROJECT};
use checklist_difftest_support::browser::reader::{LOGIN, ORIGIN, Reader, enroll};
use checklist_domain::{
    backup_records::{Method, RestoreSource},
    identity::{Digest, Permission, Signature},
};
use checklist_store_admission::queues::WorkerLane;
use checklist_store_admission::{
    Access, Authorize, Caller, CommandId, IssuerKind, OperationState, ReceiptOutcome, Scope,
};
use checklist_store_core::{Error, VerifiedBrowserOwner, with_verified_browser_owner};
use checklist_store_identity::browser::BrowserOwnerIntent;
use checklist_store_identity::owner::OwnerHeaders;
use checklist_store_records_service::backup_records as record_service;
use checklist_store_runtime::backup_records::BackupRecords;
use checklist_store_runtime::identity::{BrowserRequest, Mutation};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

struct BrowserRunner;

impl Authorize for BrowserRunner {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        assert_eq!(caller.principal(), OWNER_PRINCIPAL);
        assert_eq!(scope, Scope::Installation);
        Ok(())
    }
}

async fn seed_verified_backup(f: &Fixture) -> String {
    let backup_id = Uuid::new_v4().to_string();
    let manifest_object = Uuid::new_v4();
    let digest = Digest::hash(b"browser-restore-manifest");
    let key = format!("system/backups/{backup_id}/manifest/{manifest_object}");
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
            bucket,bucket_role,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,$2,'backup_manifest',1,1,'checklist-recovery','operator_recovery',$3,
            'manifest.json',24,$4,'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(manifest_object)
    .bind(PROJECT)
    .bind(&key)
    .bind(digest.as_bytes())
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at,verified_at,
            manifest_object,manifest_sha256,logical_bytes)
         VALUES($1,1,'complete',clock_timestamp(),clock_timestamp(),$2,$3,24)",
    )
    .bind(&backup_id)
    .bind(manifest_object)
    .bind(digest.as_bytes())
    .execute(&f.pool)
    .await
    .unwrap();
    backup_id
}

async fn sign_browser_restore(
    f: &Fixture,
    reader: &Reader,
    cmd_id: CommandId,
    args: &Value,
) -> (String, OwnerHeaders) {
    let req = BrowserRequest {
        access: reader.credentials.access_token.clone(),
        login: LOGIN.into(),
        origin: ORIGIN.into(),
        session: reader.session.clone(),
    };
    let intent = BrowserOwnerIntent {
        method: "restore_preview",
        project: None,
        command_id: cmd_id,
        args,
    };
    let challenge = f.service.browser_owner_challenge(&req, intent).await.unwrap();
    let wire: Value = serde_json::to_value(&challenge).unwrap();
    let challenge_id: Uuid = serde_json::from_value(wire["challenge_id"].clone()).unwrap();
    let admission = wire["command_admission"].as_str().unwrap().to_owned();
    let sig_wire = reader.key.sign_bytes(&serde_jcs::to_vec(&wire["envelope"]).unwrap());
    let signature: Signature = serde_json::from_value(json!(sig_wire)).unwrap();
    let headers = OwnerHeaders {
        device_id: reader.credentials.issuer_id.clone(),
        challenge_id,
        signature,
    };
    (admission, headers)
}

async fn submit_browser_restore(f: &Fixture, reader: &Reader, backup_id: &str) -> (Uuid, Uuid) {
    let args = json!({"backup_id": backup_id});
    let cmd_id = CommandId::generate();
    let (admission, headers) = sign_browser_restore(f, reader, cmd_id, &args).await;
    let challenge_id = headers.challenge_id;
    let cmd_str = cmd_id.to_string();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let verified = VerifiedBrowserOwner {
        login: LOGIN.into(),
        origin: ORIGIN.into(),
        session: reader.session.clone(),
    };
    let mutation = Mutation {
        command_id: &cmd_str,
        admission: Some(&admission),
        signature: Some(&headers),
    };
    let receipt = with_verified_browser_owner(
        verified,
        service.submit(
            &reader.credentials.access_token,
            None,
            Method::RestorePreview,
            &args,
            mutation,
        ),
    )
    .await
    .unwrap();
    let ReceiptOutcome::Operation(op) = receipt.outcome else {
        panic!("expected queued restore_preview operation");
    };
    assert_eq!(op.state, OperationState::Queued);
    (op.id, challenge_id)
}

pub(crate) async fn browser_reader_restore_proof_verifies_and_non_owners_refused() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let backup_id = seed_verified_backup(&f).await;
    let reader = enroll(&f).await;
    let (op_id, challenge_id) = submit_browser_restore(&f, &reader, &backup_id).await;

    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let lease = f.store.claim_jobs(&lane, 1).await.unwrap().pop().unwrap();
    let caller = Caller::Issuer {
        id: &reader.credentials.issuer_id,
        principal: OWNER_PRINCIPAL,
        kind: IssuerKind::BrowserReader,
        generation: 1,
        authority_epoch: 1,
    };
    let run = f
        .store
        .start_operation(caller, Scope::Installation, op_id, &lease, &BrowserRunner)
        .await
        .unwrap();

    let mut tx = f.pool.begin().await.unwrap();
    let selected = record_service::begin_restore(&mut tx, &run, &lease)
        .await
        .unwrap()
        .expect("browser_reader proof must verify in begin_restore");
    assert_eq!(selected.source, RestoreSource::BackupId(backup_id));
    tx.rollback().await.unwrap();

    assert_refused_in_tx(&f, &run, &lease, challenge_id, &reader.credentials.issuer_id).await;
}

async fn assert_refused_in_tx(
    f: &Fixture,
    run: &checklist_store_admission::OperationRun,
    lease: &checklist_store_admission::queues::Lease,
    challenge_id: Uuid,
    reader_id: &str,
) {
    let (_, machine) = f.machine(Permission::Write).await;
    for sql in [
        "UPDATE checklist.owner_proofs SET proof_kind='owner_device' WHERE challenge_id=$1",
        "UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp() WHERE id=$2",
        "UPDATE checklist.owner_proofs SET device_id=$3 WHERE challenge_id=$1",
    ] {
        let mut tx = f.pool.begin().await.unwrap();
        sqlx::query(sql)
            .bind(challenge_id)
            .bind(reader_id)
            .bind(&machine.issuer_id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let Err(err) = record_service::begin_restore(&mut tx, run, lease).await else {
            panic!("expected Unauthorized for {sql}");
        };
        assert!(matches!(err, Error::Unauthorized), "expected Unauthorized for {sql}, got {err:?}");
        tx.rollback().await.unwrap();
    }
}
