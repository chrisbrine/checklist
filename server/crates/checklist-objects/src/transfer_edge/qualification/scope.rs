use super::*;
use crate::backend::AgentScope;

pub(super) async fn portable(fx: &Fixture) {
    let issuer = fx.issuer().await;
    let export = Uuid::new_v4();
    let object = Uuid::new_v4();
    let key = Locator::new(EXPORTS, &format!("portable/{export}/fixture")).unwrap();
    let body = b"portable manifest";
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,
          bucket_role,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,'fixture',1,1,$2,'portable_export',$3,'fixture',$4,$5,'available',now(),now())",
    ).bind(object).bind(EXPORTS).bind(key.key()).bind(body.len() as i64)
        .bind(hash(body).as_slice()).execute(&fx.pool).await.unwrap();
    fx.raw_garage
        .put_object()
        .bucket(EXPORTS)
        .key(key.key())
        .body(body.to_vec().into())
        .send()
        .await
        .unwrap_or_else(|_| panic!("portable fixture seed PUT"));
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
         format_version,manifest_object,manifest_digest,published_at)
         VALUES($1,'fixture',$2,$3,$4,1,$5,$6,now())",
    )
    .bind(export)
    .bind(&issuer)
    .bind(scope.as_slice())
    .bind(fx.incarnation)
    .bind(object)
    .bind(hash(body).as_slice())
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.portable_export_items(export_id,object_id,ordinal) VALUES($1,$2,0)",
    )
    .bind(export)
    .bind(object)
    .execute(&fx.pool)
    .await
    .unwrap();

    let hold = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.storage_holds(id,object_id,revision,kind,state,expires_at)
         VALUES($1,$2,1,'transfer','active',now()+interval '1 hour')",
    )
    .bind(&hold)
    .bind(object)
    .execute(&fx.pool)
    .await
    .unwrap();
    let expiry = Duration::from_secs(60);
    let grant = Uuid::new_v4();
    let transfer = fx
        .signer
        .sign(grant, 1, key.clone(), Transfer::Get { range: None }, expiry)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.transfer_grants(id,object_id,method,source_scope,generation,locator,
         expected_bytes,hold_id,created_at,expires_at,issuer_id,issuer_generation,portable_export_id)
         VALUES($1,$2,'GET',$3,1,$4,$5,$6,now(),now()+interval '1 minute',$7,1,$8)",
    ).bind(grant).bind(object).bind(scope.as_slice())
        .bind(serde_json::to_value(&transfer.binding).unwrap()).bind(body.len() as i64)
        .bind(hold).bind(issuer).bind(export).execute(&fx.pool).await.unwrap();
    let edge = fx.edge(fx.garage, Duration::from_secs(30)).await;
    let response = edge.get(&transfer).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(&response.bytes().await.unwrap()[..], body);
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
    sqlx::query("UPDATE checklist.portable_exports SET scope_digest=$2 WHERE id=$1")
        .bind(export)
        .bind(hash(b"new scope").as_slice())
        .execute(&fx.pool)
        .await
        .unwrap();
    assert_eq!(edge.get(&transfer).await.status(), StatusCode::FORBIDDEN);
    println!(
        "2C owner portable manifest, listed exact locator, scope rollover, and recovery exclusion: pass"
    );
}

pub(super) async fn broker_revocation(fx: &Fixture) {
    // Matching column/lock surface from the 5A migration. The fixture covers the
    // edge's reads of authority rows without depending on unmerged identity code.
    sqlx::raw_sql(
        "CREATE TABLE checklist.identity_machines (
            issuer_id checklist.entity_id PRIMARY KEY, providers jsonb NOT NULL);
         CREATE TABLE checklist.identity_workspace_capabilities (
            workspace_id checklist.entity_id PRIMARY KEY, capabilities jsonb NOT NULL);
         CREATE TABLE checklist.identity_broker_sessions (
            session_id checklist.entity_id PRIMARY KEY,
            machine_generation bigint NOT NULL, workspace_id checklist.entity_id NOT NULL,
            workspace_revision bigint NOT NULL, machine_grant_generation bigint NOT NULL,
            attestation jsonb NOT NULL);",
    )
    .execute(&fx.pool)
    .await
    .unwrap();

    let body = [13; 2048];
    let object = fx.object(&body, "available").await;
    let edge = fx.edge(fx.garage, Duration::from_secs(30)).await;
    for revoke_machine in [false, true] {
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
        let mut grant = fx
            .read(
                &session,
                &object,
                Some(ReadRange::new(1, 3).unwrap()),
                Duration::from_secs(60),
            )
            .await;
        grant.binding.agent_scope = Some(AgentScope {
            role: "worker".into(),
            capability: "fixture.read".into(),
        });
        sqlx::query("UPDATE checklist.transfer_grants SET locator=$2 WHERE id=$1")
            .bind(id(&grant))
            .bind(serde_json::to_value(&grant.binding).unwrap())
            .execute(&fx.pool)
            .await
            .unwrap();
        let response = edge.get(&grant).await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(&response.bytes().await.unwrap()[..], &[13; 3]);
        fx.wait_admissions(0).await;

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
        assert_eq!(edge.get(&grant).await.status(), StatusCode::FORBIDDEN);
    }
    println!(
        "2C agent range and refusal after machine issuer or machine project grant revocation: pass"
    );
}
