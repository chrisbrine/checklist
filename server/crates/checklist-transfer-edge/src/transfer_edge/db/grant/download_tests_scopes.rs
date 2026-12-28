use super::*;
use crate::backend::BrowserParent;

pub(super) async fn verify_project_icon_hold_and_ref(fx: &DbFixture) {
    let owner = fx.owner().await;
    let body = b"icon-bytes";
    let (object_id, locator) = fx.managed_object("project_icon", body).await;
    sqlx::query("INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active) VALUES($1,'project',$2,'icon',$2,NULL,true)")
        .bind(object_id).bind(&fx.project).execute(&fx.pool).await.unwrap();
    let hold = insert_hold(
        fx, Some(&fx.project), object_id, "project_icon_reader", Some(&owner),
        json!({"object_version": 1, "sha256": hex_sha256(body)}),
    ).await;
    let adm = fx.admit_and_check(GrantSeed::base(&owner, object_id, &locator, body.len() as u64, &hold)).await;
    sqlx::query("UPDATE checklist.object_references SET active=false WHERE object_id=$1")
        .bind(object_id).execute(&fx.pool).await.unwrap();
    fx.assert_forbidden(&adm).await;
    fx.authority.end(&adm).await.unwrap();
}

async fn seed_browser_reader(fx: &DbFixture) -> (String, Uuid) {
    let issuer = format!("browser-{}", Uuid::new_v4().simple());
    let (family, approval, zero) = (Uuid::new_v4(), Uuid::new_v4(), [0u8; 32]);
    sqlx::query(
        "INSERT INTO checklist.auth_enrollments(id,purpose,verifier,verifier_version,authorized_scope,
          target_key_fingerprint,target_key_purpose,approval_binding,authority_epoch,expires_at)
         VALUES($1,'first_owner',$2,1,'{}',$2,'owner_signing',$2,1,clock_timestamp()+interval '1 hour')",
    )
    .bind(approval).bind(zero.as_slice()).execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at) VALUES($1,$1,'browser_reader',1,clock_timestamp())")
        .bind(&issuer).execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.identity_browser_readers(issuer_id,login,web_origin,approval_id) VALUES($1,'owner','https://web.test',$2)")
        .bind(&issuer).bind(approval).execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.identity_token_families(id,issuer_id,incarnation,authority_epoch) VALUES($1,$2,$3,1)")
        .bind(family).bind(&issuer).bind(fx.incarnation).execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities) VALUES($1,$2,1,'[\"projects_read\",\"media_read\"]')")
        .bind(&fx.project).bind(&issuer).execute(&fx.pool).await.unwrap();
    (issuer, family)
}

async fn seed_browser_hold(fx: &DbFixture, issuer: &str, family: Uuid, object_id: Uuid, body: &[u8]) -> (String, BrowserScope) {
    sqlx::query("INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active) VALUES($1,'project',$2,'icon',$2,NULL,true)")
        .bind(object_id).bind(&fx.project).execute(&fx.pool).await.unwrap();
    let hold = insert_hold(
        fx, Some(&fx.project), object_id, "project_icon_reader", Some(issuer),
        json!({"object_version": 1, "sha256": hex_sha256(body)}),
    ).await;
    sqlx::query(
        "INSERT INTO checklist.identity_browser_read_holds(hold_id,issuer_id,family_id,project_id,grant_generation,object_id,object_version,object_sha256,parent_capability,delivery_deadline,release_verifier)
         VALUES($1,$2,$3,$4,1,$5,1,$6,'projects_read',clock_timestamp()+interval '30 minutes',$6)",
    )
    .bind(&hold).bind(issuer).bind(family).bind(&fx.project).bind(object_id).bind(sha256(body).as_slice())
    .execute(&fx.pool).await.unwrap();
    let scope = BrowserScope {
        issuer_id: issuer.into(), family_id: family, project_id: fx.project.clone(), grant_generation: 1,
        object_id, object_version: 1, object_sha256: hex_sha256(body),
        hold_id: hold.clone(), parent_capability: BrowserParent::Projects,
    };
    (hold, scope)
}

pub(super) async fn verify_browser_read_cte(fx: &DbFixture) {
    let (issuer, family) = seed_browser_reader(fx).await;
    let body = b"browser-icon";
    let (object_id, locator) = fx.managed_object("project_icon", body).await;
    let (hold, scope) = seed_browser_hold(fx, &issuer, family, object_id, body).await;
    let mut seed = GrantSeed::base(&issuer, object_id, &locator, body.len() as u64, &hold);
    seed.browser_scope = Some(scope);
    let adm = fx.admit_and_check(seed).await;
    sqlx::query("UPDATE checklist.identity_browser_read_holds SET admissions_closed_at=clock_timestamp() WHERE hold_id=$1")
        .bind(&hold).execute(&fx.pool).await.unwrap();
    fx.assert_forbidden(&adm).await;
    fx.authority.end(&adm).await.unwrap();
}

async fn seed_portable_export(fx: &DbFixture, owner: &str, manifest: &[u8], part: &[u8]) -> (Uuid, Uuid) {
    let (export_id, manifest_id, part_id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for (oid, body) in [(manifest_id, manifest), (part_id, part)] {
        let key = format!("portable/{export_id}/{oid}");
        sqlx::query(
            "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,
              bucket_role,object_key,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$1,'export',1,1,$2,'portable_export',$3,'part',$4,$5,'available',now(),now())",
        )
        .bind(oid).bind(EXPORTS).bind(&key).bind(body.len() as i64).bind(sha256(body).as_slice())
        .execute(&fx.pool).await.unwrap();
    }
    sqlx::query("INSERT INTO checklist.backup_generations(id,revision,state,created_at,completed_at) VALUES('bk-cl995',1,'complete',now(),now())")
        .execute(&fx.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.portable_exports(id,backup_id,principal,scope_digest,incarnation,format_version,
          manifest_object,manifest_digest,published_at,project_id,issuer_id,issuer_generation,grant_generation)
         VALUES($1,'bk-cl995',$2,$3,$4,1,$5,$6,now(),$7,$2,1,1)",
    )
    .bind(export_id).bind(owner).bind(sha256(b"scope").as_slice()).bind(fx.incarnation)
    .bind(manifest_id).bind(sha256(manifest).as_slice()).bind(&fx.project)
    .execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.portable_export_items(export_id,object_id,ordinal) VALUES($1,$2,0),($1,$3,1)")
        .bind(export_id).bind(manifest_id).bind(part_id).execute(&fx.pool).await.unwrap();
    (export_id, part_id)
}

pub(super) async fn verify_portable_export_cte(fx: &DbFixture) {
    let owner = fx.owner().await;
    let (manifest_body, part_body) = (b"manifest", b"portable-part");
    let (export_id, part_id) = seed_portable_export(fx, &owner, manifest_body, part_body).await;
    let hold = insert_hold(fx, None, part_id, "transfer", None, json!({})).await;
    let locator = Locator::new(EXPORTS, &format!("portable/{export_id}/{part_id}")).unwrap();
    let mut seed = GrantSeed::base(&owner, part_id, &locator, part_body.len() as u64, &hold);
    seed.portable_export = Some((export_id, sha256(manifest_body), sha256(part_body)));
    let adm = fx.admit_and_check(seed).await;
    sqlx::query("UPDATE checklist.portable_exports SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(export_id).execute(&fx.pool).await.unwrap();
    fx.assert_forbidden(&adm).await;
    fx.authority.end(&adm).await.unwrap();
}

async fn seed_agent_broker(fx: &DbFixture) -> (String, String) {
    let (m, w, s) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let att = json!({
        "workspace_id": w, "root_ref": "cl995", "root_fingerprint": "2a".repeat(32),
        "binding_scope": "cl995", "provider": "codex", "roles": ["worker"], "capabilities": ["cl995.read"],
    });
    sqlx::query("INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at) VALUES($1,$1,'machine',1,now()),($2,$2,'agent_session',1,now())")
        .bind(&m).bind(&s).execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.identity_machines VALUES($1,'[\"codex\"]')")
        .bind(&m).execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.workspace_grants(id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission) VALUES($1,$2,$3,1,'cl995',$4,'cl995','read')")
        .bind(&w).bind(&fx.project).bind(&m).bind([0x2au8; 32].as_slice()).execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities) VALUES($1,$2,1,NULL,'[\"cl995.read\"]'),($1,$3,1,$4,'[\"cl995.read\"]')")
        .bind(&fx.project).bind(&m).bind(&s).bind(&w).execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.identity_workspace_capabilities VALUES($1,'[\"cl995.read\"]')")
        .bind(&w).execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.sessions(id,revision,principal,machine_id,provider,authorization_generation,state) VALUES($1,1,$1,$2,'codex',1,'active')")
        .bind(&s).bind(&m).execute(&fx.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.identity_broker_sessions VALUES($1,1,$2,1,1,$3)")
        .bind(&s).bind(&w).bind(att).execute(&fx.pool).await.unwrap();
    (m, s)
}

pub(super) async fn verify_agent_read_cte(fx: &DbFixture) {
    let (machine, session) = seed_agent_broker(fx).await;
    let body = b"agent-read-body";
    let (object_id, locator) = fx.managed_object("file", body).await;
    let hold = insert_hold(fx, Some(&fx.project), object_id, "transfer", None, json!({})).await;
    let mut seed = GrantSeed::base(&session, object_id, &locator, body.len() as u64, &hold);
    seed.agent_scope = Some(AgentScope { role: "worker".into(), capability: "cl995.read".into() });
    let adm = fx.admit_and_check(seed).await;
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=now(),generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
        .bind(&fx.project).bind(&machine).execute(&fx.pool).await.unwrap();
    fx.assert_forbidden(&adm).await;
    fx.authority.end(&adm).await.unwrap();
}
