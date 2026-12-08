use super::*;
use checklist_store_records_service::backup_records as record_service;

pub(crate) async fn retention_crosses_inventory_pages() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (old, _) = backup(&f, &service, 700).await;
    let (pinned, _) = backup(&f, &service, 699).await;
    complete(
        submit(
            &f,
            &service,
            Method::RetentionSet,
            json!({"backup_keep_count":1365}),
        )
        .await,
    );
    complete(
        submit(
            &f,
            &service,
            Method::Pin,
            json!({"backup_id":pinned,"pinned":true}),
        )
        .await,
    );
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at,verified_at,manifest_object,manifest_sha256)
         SELECT 'same-'||lpad(n::text,4,'0'),1,'complete',date_trunc('day',statement_timestamp()),statement_timestamp(),
                g.manifest_object,g.manifest_sha256
         FROM checklist.backup_generations g CROSS JOIN generate_series(1,1365) AS n WHERE g.id=$1",
    ).bind(&old).execute(&f.pool).await.unwrap();
    let planned = preview(&f).await;
    assert_eq!(planned["snapshot_count"], 1367);
    assert_eq!(planned["prune_count"], 1);
    assert!(kept(&planned, "same-1365", "newest"));
    assert!(kept(&planned, &pinned, "owner_pinned"));
    assert_prune_inventory(&f, &planned, &old).await;
}

pub(crate) async fn retention_counts_only_verified_usable_generations() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (old, _) = backup(&f, &service, 0).await;
    let (missing_object, _) = backup(&f, &service, 0).await;
    complete(
        submit(
            &f,
            &service,
            Method::RetentionSet,
            json!({"backup_keep_count":1}),
        )
        .await,
    );
    sqlx::query(
        "UPDATE checklist.backup_generations SET created_at=date_trunc('day',statement_timestamp()) WHERE id=$1",
    ).bind(&old).execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at,verified_at,manifest_object,manifest_sha256)
         SELECT 'missing-verification',1,'complete',statement_timestamp(),NULL,manifest_object,manifest_sha256
         FROM checklist.backup_generations WHERE id=$1
         UNION ALL SELECT 'missing-manifest',1,'complete',statement_timestamp(),statement_timestamp(),NULL,NULL",
    ).bind(&old).execute(&f.pool).await.unwrap();
    sqlx::query(
        "UPDATE checklist.objects m SET state='missing'
         FROM checklist.backup_generations g WHERE g.id=$1 AND m.id=g.manifest_object",
    )
    .bind(&missing_object)
    .execute(&f.pool)
    .await
    .unwrap();
    let planned = preview(&f).await;
    assert!(kept(&planned, &old, "newest"));
    assert!(kept(
        &planned,
        "missing-verification",
        "verification_unavailable"
    ));
    assert!(kept(
        &planned,
        "missing-manifest",
        "verification_unavailable"
    ));
    assert!(kept(&planned, &missing_object, "verification_unavailable"));
    assert_eq!(planned["prune_count"], 0);
}

pub(crate) async fn retention_uses_signed_installation_count() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (old, _) = backup(&f, &service, 60).await;
    let (middle, _) = backup(&f, &service, 50).await;
    let (newest, _) = backup(&f, &service, 40).await;
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at)
                 VALUES('newer-unverified',1,'incomplete',clock_timestamp())",
    )
    .execute(&f.pool)
    .await
    .unwrap();

    assert_initial_keep_count(&f, &old, &middle, &newest).await;
    save_signed_keep_count(&f, &service).await;
    let one = preview(&f).await;
    assert_eq!(one["backup_keep_count"], 1);
    assert_eq!(one["prune_count"], 2);
    assert!(kept(&one, &newest, "newest"));
    assert!(!kept(&one, &middle, "newest"));
}

pub(crate) async fn retention_protects_the_pre_upgrade_backup() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (pre_upgrade, _) = backup(&f, &service, 51).await;
    let (old, _) = backup(&f, &service, 50).await;
    let (newest, _) = backup(&f, &service, 49).await;
    complete(
        submit(
            &f,
            &service,
            Method::RetentionSet,
            json!({"backup_keep_count":1}),
        )
        .await,
    );
    release_upgrade_protection(&f, &service, &pre_upgrade, &newest, &old).await;
}

pub(crate) async fn large_restore_preview_preserves_the_owner_projection() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (backup_id, digest) = backup(&f, &service, 50).await;
    let outcome = submit(
        &f,
        &service,
        Method::RestorePreview,
        json!({"backup_id":backup_id}),
    )
    .await;
    let (id, lease, run) = start(&f, outcome).await;
    let name = "🧪".repeat(200);
    let projects = (0..200)
        .map(|index| PreviewProject {
            id: format!("fixture-{index:03}"),
            name: name.clone(),
            archived: false,
        })
        .collect();
    let verified = VerifiedRestore {
        source: RestoreSource::BackupId(backup_id.clone()),
        manifest_sha256: digest,
        result: RestoreResult::Preview(PreviewSummary {
            schema: 5,
            store_id: f.store.identity().server_id,
            captured_at: None,
            verified_at: OffsetDateTime::UNIX_EPOCH,
            record_families: [("project".into(), 201)].into(),
            project_count: 201,
            projects,
            managed_files: 0,
            managed_bytes: 0,
            unavailable_count: 0,
            unavailable: Vec::new(),
            external_reference_count: 0,
        }),
    };
    f.store
        .finish_operation(
            (owner(), Scope::Installation),
            &run,
            &lease,
            &Runner,
            async |db| record_service::finish_restore(db, &run, &lease, &verified).await,
        )
        .await
        .unwrap();
    assert_detached_restore_preview(&f, id, &backup_id, &name).await;
}

async fn assert_prune_inventory(f: &Fixture, planned: &Value, old: &str) {
    let mut tx = f.pool.begin().await.unwrap();
    let mut emitted = 0;
    let streamed = records::scan_prune_preview(&mut tx, Selection::Complete, async |_, _| {
        emitted += 1;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(emitted, 1367);
    assert_eq!(streamed["preview_sha256"], planned["preview_sha256"]);
    let stale = records::stage_prune(
        &mut tx,
        Selection::Complete,
        Digest::hash(b"stale review"),
        async |_, _| Ok(()),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(stale.code(), "BACKUP_PRUNE_PREVIEW_CHANGED");
    assert!(records::retiring(&mut tx, old).await.unwrap().is_none());
    let mut admitted = 0;
    records::stage_prune(
        &mut tx,
        Selection::Complete,
        serde_json::from_value(planned["preview_sha256"].clone()).unwrap(),
        async |_, retirement| {
            assert_eq!(retirement.backup_id, old);
            admitted += 1;
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(admitted, 1);
    tx.rollback().await.unwrap();
}

async fn save_signed_keep_count(f: &Fixture, service: &BackupRecords) {
    let args = json!({"backup_keep_count":1});
    let signed = sign_command(f, Method::RetentionSet.name(), None, &args).await;
    let save = || {
        api::submit(
            service,
            &f.owner.access_token,
            None,
            Method::RetentionSet,
            &args,
            signed.mutation(),
        )
    };
    assert!(
        api::submit(
            service,
            &f.owner.access_token,
            None,
            Method::RetentionSet,
            &args,
            Mutation {
                signature: None,
                ..signed.mutation()
            }
        )
        .await
        .is_err()
    );
    assert!(
        api::submit(
            service,
            &f.owner.access_token,
            None,
            Method::RetentionSet,
            &json!({"backup_keep_count":3}),
            signed.mutation(),
        )
        .await
        .is_err()
    );
    let receipt = save().await.unwrap().outcome;
    assert_eq!(save().await.unwrap().outcome, receipt);
    assert_eq!(complete(receipt)["backup_keep_count"], 1);
}

async fn release_upgrade_protection(
    f: &Fixture,
    service: &BackupRecords,
    pre_upgrade: &str,
    newest: &str,
    old: &str,
) {
    let release = json!({"backup_id":pre_upgrade,"pinned":false,"retire_upgrade_protection":true});
    for protection in ["prepared", "current", "historical"] {
        sqlx::query("UPDATE checklist.backup_generations SET upgrade_protection=$2 WHERE id=$1")
            .bind(pre_upgrade)
            .bind(protection)
            .execute(&f.pool)
            .await
            .unwrap();
        let planned = preview(f).await;
        assert!(kept(&planned, pre_upgrade, "protected_upgrade"));
        assert!(kept(&planned, newest, "newest"));
        assert_protected_prune_plan(f, &planned, old).await;
        if protection != "historical" {
            // Only historical protection can be retired; the row keeps the rest.
            let signed = sign_command(f, Method::Pin.name(), None, &release).await;
            let token = &f.owner.access_token;
            let refused = api::submit(
                service,
                token,
                None,
                Method::Pin,
                &release,
                signed.mutation(),
            );
            error_code(refused.await, "CONFLICT");
            continue;
        }
        let result = complete(submit(f, service, Method::Pin, release.clone()).await);
        assert!(result["upgrade_protection"].is_null());
    }
    assert_eq!(preview(f).await["prune_count"], 2);
}

async fn assert_detached_restore_preview(f: &Fixture, id: Uuid, backup_id: &str, name: &str) {
    let OperationState::Succeeded(ReceiptBody::Payload(payload)) = state(f, id).await else {
        panic!("large restore preview should have a detached receipt");
    };
    let body: Value = sqlx::query_scalar(
        "SELECT convert_from(string_agg(data,''::bytea ORDER BY ordinal),'UTF8')::jsonb
         FROM checklist.payload_parts WHERE payload_id=$1",
    )
    .bind(payload)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(body["project_count"], 201);
    assert_eq!(body["projects"].as_array().unwrap().len(), 200);
    assert_eq!(
        body["projects"][199],
        json!({"id":"fixture-199","name":name,"archived":false})
    );
    assert_eq!(body["backup_id"], json!(backup_id));
}

async fn assert_initial_keep_count(f: &Fixture, old: &str, middle: &str, newest: &str) {
    let two = preview(f).await;
    assert_eq!(two["backup_keep_count"], 2);
    assert_eq!(two["prune_count"], 1);
    assert!(kept(&two, middle, "newest") && kept(&two, newest, "newest"));
    assert!(!kept(&two, old, "newest"));
    assert!(kept(&two, "newer-unverified", "unrecorded_or_incomplete"));
    for malformed in [
        br#"{"backup_keep_count":0}"#.as_slice(),
        br#"{"backup_keep_count":-1}"#,
        br#"{"backup_keep_count":1.5}"#,
        br#"{"backup_keep_count":"1"}"#,
        br#"{"backup_keep_count":2147483648}"#,
        br#"{"backup_keep_count":1,"backup_keep_count":2}"#,
        br#"{"newest_count":1,"daily_days":0}"#,
    ] {
        assert!(api::decode_arguments(Method::RetentionSet, malformed).is_err());
    }
}

async fn assert_protected_prune_plan(f: &Fixture, planned: &Value, old: &str) {
    let mut tx = f.pool.begin().await.unwrap();
    let admitted = records::admit_prune(
        &mut tx,
        Selection::Complete,
        serde_json::from_value(planned["preview_sha256"].clone()).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].backup_id, old);
    tx.rollback().await.unwrap();
}
