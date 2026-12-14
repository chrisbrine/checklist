use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, OWNER_ID, OWNER_PRINCIPAL, PROJECT, machine_approval,
    native_binding, pair, sign_command,
};
use checklist_api::project_transfer as api;
use checklist_domain::{
    identity::{Audience, EnrollmentPurpose, KeyPurpose, Permission},
    project_transfer::{Method, sha256},
};
use checklist_store_admission::{Caller, IssuerKind, ReceiptOutcome, Scope};
use checklist_store_core::Error;
use checklist_store_project_transfer::service::StageReader;
use checklist_store_runtime::identity::Mutation;
use checklist_store_runtime::project_transfer::{ObjectStageReader, ProjectTransfer};
use object_store::{ObjectStoreExt, memory::InMemory, path::Path};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn run() {
    let f = Fixture::new().await;
    let upload = check_staged_import(&f).await;
    let service = ProjectTransfer::new(f.store.clone(), f.service.clone());
    let worker = enroll_transfer_worker(&f).await;
    check_worker_permission(&f, &service, &worker, &upload).await;
}

async fn check_staged_import(f: &Fixture) -> String {
    let source = include_bytes!("../../fixtures/3Hc/project.json");
    let bucket = Arc::new(InMemory::new());
    let object = Uuid::new_v4();
    let series = Uuid::new_v4();
    let upload = Uuid::new_v4();
    let object_key = format!("projects/{PROJECT}/shared/project_import/{series}/v1/project.json");
    let path = Path::parse(&object_key).unwrap();
    bucket.put(&path, source.to_vec().into()).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,bucket,object_key,
           display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$2,$3,'project_import',1,1,'managed-fixture',$4,'project.json',$5,decode($6,'hex'),
           'available',statement_timestamp(),statement_timestamp())",
    ).bind(object).bind(series).bind(PROJECT).bind(object_key).bind(source.len() as i64).bind(sha256(source))
     .execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.uploads(id,object_id,principal,grant_generation,staging_key,expires_at,state,revision,
          issuer_id,issuer_generation,authority_epoch,incarnation,capability)
         VALUES($1,$2,$3,1,$4,statement_timestamp()+interval '1 hour','published',1,$5,1,1,$6,'object_upload_reserve')",
    ).bind(upload).bind(object).bind(OWNER_PRINCIPAL).bind(format!("staging/{upload}/project.json"))
     .bind(OWNER_ID).bind(f.store.identity().incarnation).execute(&f.pool).await.unwrap();

    let upload = upload.to_string();
    check_stage_scope(f, bucket, &path, source, &upload).await;
    upload
}

async fn check_stage_scope(
    f: &Fixture,
    bucket: Arc<InMemory>,
    path: &Path,
    source: &[u8],
    upload: &str,
) {
    let caller = Caller::Issuer {
        principal: OWNER_PRINCIPAL,
        id: OWNER_ID,
        kind: IssuerKind::OwnerDevice,
        generation: 1,
        authority_epoch: 1,
    };
    let scope = |id| Scope::Project {
        id,
        grant_generation: 1,
    };
    let stages = ObjectStageReader::new(
        f.store.clone(),
        bucket.clone(),
        "managed-fixture",
        "exports-fixture",
    )
    .unwrap();
    assert_eq!(
        stages
            .load(caller, scope(PROJECT), upload)
            .await
            .unwrap()
            .document,
        source
    );
    assert!(matches!(
        stages.load(caller, scope(OTHER_PROJECT), upload).await,
        Err(Error::NotFound)
    ));
    bucket
        .put(path, vec![b' '; source.len()].into())
        .await
        .unwrap();
    assert!(matches!(
        stages.load(caller, scope(PROJECT), upload).await,
        Err(Error::Conflict)
    ));
}

async fn enroll_transfer_worker(f: &Fixture) -> String {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].capabilities = api::WORKER_COMMANDS
        .iter()
        .chain(api::QUERIES)
        .map(|method| method.name().into())
        .collect();
    let mut binding = native_binding();
    binding
        .capabilities
        .clone_from(&approval.workspaces[0].capabilities);
    let target = key.target("project-transfer-machine", KeyPurpose::MachineAttestation);
    let purpose = EnrollmentPurpose::MachineEnroll;
    let signed = sign_command(
        f,
        "POST /v1/auth/machines/enrollments",
        None,
        &json!({"purpose":purpose,"target":target,"machine":approval}),
    )
    .await;
    let approved = f
        .service
        .approve_enrollment(
            &f.owner.access_token,
            signed.mutation(),
            target,
            Some(approval),
            purpose,
        )
        .await
        .unwrap()
        .1
        .unwrap();
    let machine = pair(&f.service, Audience::Machine, &approved, &key).await;
    f.agent(&key, &machine, &binding).await.access_token
}

async fn check_worker_permission(
    f: &Fixture,
    service: &ProjectTransfer,
    worker: &str,
    upload: &str,
) {
    let proof = f.service.mint(worker, Audience::Agent).await.unwrap();
    let command_id = proof.command_id.to_string();
    let mutation = || Mutation {
        command_id: &command_id,
        admission: Some(proof.proof()),
        signature: None,
    };
    let args = json!({"staged_upload":upload,"source_format":"checklist-project/1","source_namespace":"worker-check"});
    let error_code = |err| match err {
        checklist_store_projects::ReadError::Auth(auth) => auth.code(),
        checklist_store_projects::ReadError::Rule(code, _) => code,
    };
    assert_eq!(
        error_code(
            api::submit(service, worker, PROJECT, Method::Preview, &args, mutation())
                .await
                .unwrap_err()
        ),
        "FORBIDDEN",
    );
    assert_eq!(
        error_code(
            api::submit(
                service,
                worker,
                PROJECT,
                Method::Export,
                &json!({}),
                mutation()
            )
            .await
            .unwrap_err()
        ),
        "FORBIDDEN",
    );
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    let queued = api::submit(service, worker, PROJECT, Method::Preview, &args, mutation())
        .await
        .unwrap();
    assert!(matches!(queued.outcome, ReceiptOutcome::Operation(_)));
}
