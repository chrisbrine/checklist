use super::*;
use checklist_object_operations::backend::Locator;
use checklist_object_recovery::backups::StagedRecovery;
use checklist_store_records_service::backup_records as restoration;
use serde_json::Value;

pub(super) async fn portable(
    g: &Gear,
    backup: &BackupRecords,
    generation: Uuid,
    source_manifest: &str,
) {
    let args = refuse_export_without_projection(g, generation).await;
    let (restore_id, lease, run) = acquire_projection_source(g, backup, generation).await;
    let staged = stage_and_register_projection(g, restore_id, generation).await;
    release_projection_source(g, restore_id, &lease, &run).await;
    let (scope, export, lease, run) = start_portable_export(g, &args).await;
    assert_projection_mismatch_refused(g, export, &staged).await;
    let (part_id, part_locator) = seed_export_part_reservation(g, export).await;
    let data =
        publish_portable_export(g, scope, export, (&run, &lease), &staged, &part_locator).await;
    let (manifest_id, mut part, grant, incarnation, epoch) =
        check_export_part_read(g, export, part_id, &data).await;
    assert_export_read_scope(g, generation, manifest_id, &mut part, source_manifest).await;
    part.manifest_sha256 = data["manifest_sha256"].as_str().unwrap().into();
    assert_revoked_export_unavailable(g, manifest_id, &part, (grant, incarnation, epoch)).await;
}

async fn assert_export_unpublished(pool: &PgPool, export: Uuid) {
    let published: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.portable_exports WHERE id=$1)
          OR EXISTS(SELECT FROM checklist.transfer_grants WHERE portable_export_id=$1)",
    )
    .bind(export)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!published);
}

async fn portable_edge(db: &mut PgConnection, grant: Uuid, incarnation: Uuid, epoch: i64) -> bool {
    sqlx::query_scalar("SELECT checklist.lock_portable_transfer($1,$2,$3,$4)")
        .bind(grant)
        .bind(incarnation)
        .bind(OWNER_PRINCIPAL)
        .bind(epoch)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn check_portable_edge(
    pool: &PgPool,
    export: Uuid,
    object: Uuid,
    grant: Uuid,
    incarnation: Uuid,
    epoch: i64,
) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL statement_timeout = '1500ms'")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(portable_edge(&mut tx, grant, incarnation, epoch).await);
    tx.commit().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL statement_timeout = '1500ms'")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Normally the FK protects membership. Remove it only inside this
    // disposable transaction to prove the read-time edge fence independently.
    sqlx::query(
        "ALTER TABLE checklist.transfer_grants
                 DROP CONSTRAINT transfer_grants_portable_export_id_object_id_fkey",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("DELETE FROM checklist.portable_export_items WHERE export_id=$1 AND object_id=$2")
        .bind(export)
        .bind(object)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(!portable_edge(&mut tx, grant, incarnation, epoch).await);
    tx.rollback().await.unwrap();

    assert_changed_grants_fail_edge(pool, grant, incarnation, epoch).await;
}

fn projection() -> [Result<PortablePart, Error>; 2] {
    [
        Ok(PortablePart::Project(PortableProject {
            id: PROJECT.into(),
            name: "Fixture".into(),
            archived: false,
        })),
        Ok(PortablePart::Tickets(vec![PortableTicket {
            project_id: PROJECT.into(),
            id: "clear".into(),
            key: "CL-1".into(),
            title: "Clear reviewed object".into(),
            kind: None,
            priority: None,
            archived: false,
        }])),
    ]
}

async fn refuse_export_without_projection(g: &Gear, generation: Uuid) -> Value {
    let access = &g.f.owner.access_token;
    let args = json!({"backup_id":generation,"format_version":1});
    let proof = sign_command(&g.f, api::BACKUP_EXPORT, Some(PROJECT), &args).await;
    let denied = g
        .routes
        .export(access, PROJECT, &args, proof.mutation())
        .await
        .unwrap()
        .outcome;
    assert!(
        matches!(denied,ReceiptOutcome::Terminal(Terminal::Failure {code,..}) if code=="PORTABLE_PROJECTION_REQUIRED")
    );
    args
}

async fn acquire_projection_source(
    g: &Gear,
    backup: &BackupRecords,
    generation: Uuid,
) -> (Uuid, Lease, OperationRun) {
    let access = &g.f.owner.access_token;
    let restore_args = json!({"backup_id":generation});
    let restore_proof = sign_command(&g.f, "restore_preview", None, &restore_args).await;
    let restore = backup_api::submit(
        backup,
        access,
        None,
        Method::RestorePreview,
        &restore_args,
        restore_proof.mutation(),
    )
    .await
    .unwrap()
    .outcome;
    let (restore_id, lease, run) = start(&g.f, restore, Scope::Installation).await;
    let mut tx = g.f.pool.begin().await.unwrap();
    assert!(
        restoration::begin_restore(&mut tx, &run, &lease)
            .await
            .unwrap()
            .is_ok()
    );
    tx.commit().await.unwrap();
    (restore_id, lease, run)
}

async fn stage_and_register_projection(
    g: &Gear,
    restore_id: Uuid,
    generation: Uuid,
) -> StagedRecovery {
    let output = g.scratch.join("owned-recovery-stage");
    let staged = g
        .capture
        .stage_recovery(restore_id, generation, &output)
        .await
        .unwrap();
    assert_eq!(staged.generation(), generation);
    assert_eq!(staged.incarnation(), g.f.store.identity().incarnation);
    assert_eq!(staged.object_count(), 4);
    assert!(
        tokio::fs::read(output.join("database.pg"))
            .await
            .unwrap()
            .starts_with(b"PGDMP")
    );
    let mut tx = g.f.pool.begin().await.unwrap();
    register_projection(&mut tx, PROJECT, &staged, projection())
        .await
        .unwrap();
    assert!(
        register_projection(&mut tx, OTHER_PROJECT, &staged, projection())
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    register_projection(&mut tx, PROJECT, &staged, projection())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    staged
}

async fn release_projection_source(g: &Gear, restore_id: Uuid, lease: &Lease, run: &OperationRun) {
    g.f.store
        .finish_operation(
            (owner(), Scope::Installation),
            run,
            lease,
            &Runner,
            async |_| {
                Ok(checklist_store_admission::TransactionWork::new(
                    Terminal::Failure {
                        code: "FIXTURE_STAGE_CONSUMED".into(),
                        body: None,
                    },
                ))
            },
        )
        .await
        .unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    restoration::release_restore_hold(&mut tx, restore_id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn start_portable_export(
    g: &Gear,
    args: &Value,
) -> (Scope<'static>, Uuid, Lease, OperationRun) {
    let access = &g.f.owner.access_token;
    let proof = sign_command(&g.f, api::BACKUP_EXPORT, Some(PROJECT), args).await;
    let accepted = g
        .routes
        .export(access, PROJECT, args, proof.mutation())
        .await
        .unwrap()
        .outcome;
    let scope = Scope::Project {
        id: PROJECT,
        grant_generation: 1,
    };
    let (export, lease, run) = start(&g.f, accepted, scope).await;
    (scope, export, lease, run)
}

async fn assert_projection_mismatch_refused(g: &Gear, export: Uuid, staged: &StagedRecovery) {
    let mut wrong = projection();
    let Ok(PortablePart::Project(row)) = &mut wrong[0] else {
        unreachable!();
    };
    row.name = "Different but structurally valid".into();
    assert!(matches!(
        g.publisher
            .prepare(
                export,
                staged.manifest_sha256(),
                &g.scratch.join("wrong-projection"),
                wrong
            )
            .await,
        Err(Error::Unproved)
    ));
    let reserved: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.objects WHERE object_key LIKE 'portable/'||$1||'/%'",
    )
    .bind(export.to_string())
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(reserved, 0, "bad projection reserved permanent part IDs");
}

async fn seed_export_part_reservation(g: &Gear, export: Uuid) -> (Uuid, Locator) {
    // Seed the exact first reservation with no S3 effect, as if the worker
    // had stopped immediately after committing that row.
    let slot = serde_json::to_vec(&(export, 0)).unwrap();
    let hash = ring::digest::digest(&ring::digest::SHA256, &slot);
    let mut id: [u8; 16] = hash.as_ref()[..16].try_into().unwrap();
    id[6] = (id[6] & 0x0f) | 0x80;
    id[8] = (id[8] & 0x3f) | 0x80;
    let part_id = Uuid::from_bytes(id);
    let part_locator = g
        .exports
        .locator(&format!("portable/{export}/{part_id}"))
        .unwrap();
    let [first_part, _] = projection();
    let part_bytes = serde_json::to_vec(&first_part.unwrap()).unwrap();
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,
                   object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,'export',1,1,$2,'portable_export',$3,'export',octet_length($4::bytea),sha256($4),
                  'verifying',now(),now())",
    ).bind(part_id).bind(part_locator.bucket()).bind(part_locator.key()).bind(part_bytes)
        .execute(&g.f.pool).await.unwrap();
    assert!(g.exports.absent(&part_locator).await.unwrap());
    assert_export_unpublished(&g.f.pool, export).await;
    (part_id, part_locator)
}

async fn publish_portable_export(
    g: &Gear,
    scope: Scope<'_>,
    export: Uuid,
    work: (&OperationRun, &Lease),
    staged: &StagedRecovery,
    part_locator: &Locator,
) -> Value {
    let (run, lease) = work;
    let draft = g
        .publisher
        .prepare(
            export,
            staged.manifest_sha256(),
            &g.scratch.join("good-projection"),
            projection(),
        )
        .await
        .unwrap();
    assert!(!g.exports.absent(part_locator).await.unwrap());
    assert_export_unpublished(&g.f.pool, export).await;
    g.f.store
        .finish_operation((owner(), scope), run, lease, &Runner, async |tx| {
            checklist_api_backup::finish_export(tx, &draft).await
        })
        .await
        .unwrap();
    let final_state =
        g.f.store
            .operation_get(owner(), scope, export, &Runner)
            .await
            .unwrap()
            .state;
    let checklist_store_admission::OperationState::Succeeded(ReceiptBody::Inline(data)) =
        final_state
    else {
        panic!("export projection failed: {final_state:?}");
    };
    assert_eq!(data["part_count"], 2);
    data
}

async fn check_export_part_read(
    g: &Gear,
    export: Uuid,
    part_id: Uuid,
    data: &Value,
) -> (Uuid, PartRequest, Uuid, Uuid, i64) {
    let access = &g.f.owner.access_token;
    let manifest_id: Uuid = data["manifest_id"].as_str().unwrap().parse().unwrap();
    let mut part = PartRequest {
        export_id: export,
        manifest_sha256: data["manifest_sha256"].as_str().unwrap().into(),
        part_id: manifest_id,
    };
    let first = g.routes.part(access, PROJECT, &part).await.unwrap();
    let replay = g.routes.part(access, PROJECT, &part).await.unwrap();
    assert_eq!(first.object_id, manifest_id);
    assert_eq!(first.sha256, replay.sha256);
    assert_ne!(
        first.signed.headers.get("x-checklist-grant"),
        replay.signed.headers.get("x-checklist-grant")
    );
    part.part_id = part_id;
    let exact = g.routes.part(access, PROJECT, &part).await.unwrap();
    let grant = exact.signed.headers["x-checklist-grant"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let epoch = exact.signed.binding.authority_epoch;
    let incarnation = g.f.store.identity().incarnation;
    check_portable_edge(&g.f.pool, export, part_id, grant, incarnation, epoch).await;
    (manifest_id, part, grant, incarnation, epoch)
}

async fn assert_export_read_scope(
    g: &Gear,
    generation: Uuid,
    manifest_id: Uuid,
    part: &mut PartRequest,
    source_manifest: &str,
) {
    let access = &g.f.owner.access_token;
    part.part_id = manifest_id;
    assert!(g.routes.part(access, OTHER_PROJECT, part).await.is_err());
    let recovery_id: Uuid =
        sqlx::query_scalar("SELECT manifest_object FROM checklist.backup_generations WHERE id=$1")
            .bind(generation.to_string())
            .fetch_one(&g.f.pool)
            .await
            .unwrap();
    part.part_id = recovery_id;
    assert!(g.routes.part(access, PROJECT, part).await.is_err());
    part.part_id = manifest_id;
    part.manifest_sha256 = source_manifest.into();
    assert!(g.routes.part(access, PROJECT, part).await.is_err());
}

async fn assert_revoked_export_unavailable(
    g: &Gear,
    manifest_id: Uuid,
    part: &PartRequest,
    grant_scope: (Uuid, Uuid, i64),
) {
    let (grant, incarnation, epoch) = grant_scope;
    let access = &g.f.owner.access_token;
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=2 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(OWNER_ID)
    .execute(&g.f.pool)
    .await
    .unwrap();
    assert!(g.routes.part(access, PROJECT, part).await.is_err());
    let mut tx = g.f.pool.begin().await.unwrap();
    assert!(!portable_edge(&mut tx, grant, incarnation, epoch).await);
    tx.rollback().await.unwrap();
    let state: String = sqlx::query_scalar("SELECT state FROM checklist.objects WHERE id=$1")
        .bind(manifest_id)
        .fetch_one(&g.f.pool)
        .await
        .unwrap();
    assert_eq!(state, "expired");
}

async fn assert_changed_grants_fail_edge(
    pool: &PgPool,
    grant: Uuid,
    incarnation: Uuid,
    epoch: i64,
) {
    for statement in [
        "UPDATE checklist.transfer_grants SET expected_bytes=expected_bytes+1 WHERE id=$1",
        "UPDATE checklist.transfer_grants SET source_scope=sha256('changed') WHERE id=$1",
        "UPDATE checklist.transfer_grants SET portable_object_version=portable_object_version+1 WHERE id=$1",
        "UPDATE checklist.transfer_grants SET portable_manifest_digest=NULL,portable_object_sha256=NULL,
             portable_object_version=NULL WHERE id=$1",
    ] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SET LOCAL statement_timeout = '1500ms'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(statement)
            .bind(grant)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(!portable_edge(&mut tx, grant, incarnation, epoch).await);
        tx.rollback().await.unwrap();
    }
}
