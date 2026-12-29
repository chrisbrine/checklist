use super::*;
use checklist_domain::identity::{Digest, Origin, encode_secret};
use checklist_object_operations::backend::{BucketNames, Maintenance, MaintenanceEndpoint};
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::{Identity, InitialMode, migrate};
use checklist_store_runtime::Store;
use sqlx::{
    Connection, PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, time::Duration};

const PROJECT: &str = "proj-cl995";
const VERIFIER_KEY: [u8; 32] = [19u8; 32];
const ADMISSION_KEY: [u8; 32] = [23u8; 32];

async fn open_migrated_db(base: &PgConnectOptions) -> (PgConnectOptions, PgPool) {
    let mut ctrl = PgConnection::connect_with(base).await.unwrap();
    let db_name = format!("cl995_auth_{}", Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&mut ctrl).await.unwrap();
    let _ = ctrl.close().await;
    let opts = base.clone().database(&db_name);
    let admin = PgPoolOptions::new().max_connections(2).connect_with(opts.clone()).await.unwrap();
    migrate(&admin, checklist_store_migrations::migrator()).await.unwrap();
    (opts, admin)
}

fn hmac_sha256(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let (mut ipad, mut opad) = ([0x36u8; 64], [0x5cu8; 64]);
    for (i, &byte) in key.iter().enumerate() {
        ipad[i] ^= byte;
        opad[i] ^= byte;
    }
    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(message);
    let inner_hash = Digest::hash(&inner);
    let mut outer = Vec::with_capacity(96);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(inner_hash.as_bytes());
    Digest::hash(&outer).as_bytes().try_into().unwrap()
}

fn seal_token(identity: Identity, audience: Audience, token_id: Uuid, secret: &[u8; 32]) -> (String, [u8; 32]) {
    let purpose = format!("token:{}:access", audience.as_str());
    let mut msg = b"checklist:identity:verifier:v1\0".to_vec();
    msg.extend_from_slice(identity.server_id.as_bytes());
    msg.extend_from_slice(identity.incarnation.as_bytes());
    msg.extend_from_slice(token_id.as_bytes());
    msg.extend_from_slice(purpose.as_bytes());
    msg.push(0);
    msg.extend_from_slice(secret);
    let verifier = hmac_sha256(&VERIFIER_KEY, &msg);
    let wire = format!("{}.access.{}.{}", audience.as_str(), token_id, encode_secret(secret));
    (wire, verifier)
}

async fn seed_token(admin: &PgPool, identity: Identity, issuer_id: &str, audience: Audience) -> (Uuid, Uuid, String) {
    let (family_id, token_id, secret) = (Uuid::new_v4(), Uuid::new_v4(), [0x42u8; 32]);
    let (wire, verifier) = seal_token(identity, audience, token_id, &secret);
    sqlx::query("INSERT INTO checklist.identity_token_families(id,issuer_id,incarnation,authority_epoch) VALUES($1,$2,$3,1)")
        .bind(family_id).bind(issuer_id).bind(identity.incarnation).execute(admin).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.auth_tokens(id,family_id,issuer_id,issuer_generation,audience,kind,verifier,verifier_version,expires_at,absolute_expires_at)
         VALUES($1,$2,$3,1,$4,'access',$5,1,clock_timestamp()+interval '1 hour',clock_timestamp()+interval '1 hour')",
    )
    .bind(token_id).bind(family_id).bind(issuer_id).bind(audience.as_str()).bind(verifier.as_slice())
    .execute(admin).await.unwrap();
    (family_id, token_id, wire)
}

async fn seed_project_and_owner(admin: &PgPool, identity: Identity) -> (Uuid, Uuid, String) {
    sqlx::query(
        "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,policy_revision,
          taxonomy_revision,settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
         VALUES($1,1,'CL995','C9','allowed',1,1,1,1,30,1,1,1)",
    )
    .bind(PROJECT).execute(admin).await.unwrap();
    let owner_id = "owner-cl995";
    sqlx::query("INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at) VALUES($1,$1,'owner_device',1,clock_timestamp())")
        .bind(owner_id).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities) VALUES($1,$2,1,'{}')")
        .bind(PROJECT).bind(owner_id).execute(admin).await.unwrap();
    seed_token(admin, identity, owner_id, Audience::Owner).await
}

async fn seed_agent(admin: &PgPool, identity: Identity) -> String {
    let (machine, workspace, session) = ("machine-cl995", "ws-cl995", "agent-cl995");
    sqlx::query("INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at) VALUES($1,$1,'machine',1,now()),($2,$2,'agent_session',1,now())")
        .bind(machine).bind(session).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO checklist.identity_machines VALUES($1,'[\"codex\"]')")
        .bind(machine).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO checklist.workspace_grants(id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission) VALUES($1,$2,$3,1,'fixture',$4,'fixture','write')")
        .bind(workspace).bind(PROJECT).bind(machine).bind([0x2au8; 32].as_slice()).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities) VALUES($1,$2,1,NULL,'[\"attachment_read\"]'),($1,$3,1,$4,'[\"attachment_read\"]')")
        .bind(PROJECT).bind(machine).bind(session).bind(workspace).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO checklist.identity_workspace_capabilities VALUES($1,'[\"attachment_read\"]')")
        .bind(workspace).execute(admin).await.unwrap();
    sqlx::query("INSERT INTO checklist.sessions(id,revision,principal,machine_id,provider,authorization_generation,state) VALUES($1,1,$1,$2,'codex',1,'active')")
        .bind(session).bind(machine).execute(admin).await.unwrap();
    let att = json!({
        "workspace_id": workspace, "root_ref": "fixture", "root_fingerprint": "2a".repeat(32),
        "binding_scope": "fixture", "provider": "codex", "roles": ["worker"], "capabilities": ["attachment_read"],
    });
    sqlx::query("INSERT INTO checklist.identity_broker_sessions VALUES($1,1,$2,1,1,$3)")
        .bind(session).bind(workspace).bind(att).execute(admin).await.unwrap();
    seed_token(admin, identity, session, Audience::Agent).await.2
}

fn build_commands(pool: PgPool, identity: Identity) -> (Arc<Store>, Arc<IdentityService>, ObjectCommands) {
    let store = Arc::new(Store::for_verified_primary(pool.clone(), identity, AdmissionKey::new(&ADMISSION_KEY)));
    let origin = Origin::parse("https://checklist.test").unwrap();
    let (service, _) = IdentityService::new(store.clone(), origin, &VERIFIER_KEY, 1).unwrap();
    let service = Arc::new(service);
    let buckets = BucketNames::new("managed", "exports").unwrap();
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: "http://127.0.0.1:1", region: "us-east-1",
            key: "GK00000000000000000000002c",
            secret: "000000000000000000000000000000000000000000000000000000000000002c", ca: None,
        },
        buckets.clone(), pool.clone(),
    ).unwrap();
    let objects = Arc::new(Objects::new(buckets, maintenance, None));
    (store, service.clone(), ObjectCommands::new(service, pool, objects))
}

async fn assert_zero_object_writes(admin: &PgPool) {
    let (objects, grants, events): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.objects),
                (SELECT count(*) FROM checklist.transfer_grants),
                (SELECT count(*) FROM checklist.events)",
    )
    .fetch_one(admin).await.unwrap();
    assert_eq!((objects, grants, events), (0, 0, 0));
}

async fn assert_revocations_fail_closed(
    admin: &PgPool, commands: &ObjectCommands, caller: &Caller<'_>, issuer: &Issuer<'_>,
    (family_id, token_id): (Uuid, Uuid),
) {
    sqlx::query("UPDATE checklist.auth_tokens SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(token_id).execute(admin).await.unwrap();
    assert_eq!(commands.begin(caller, issuer, PROJECT).await.unwrap_err().status, StatusCode::UNAUTHORIZED);

    sqlx::query("UPDATE checklist.auth_tokens SET revoked_at=NULL WHERE id=$1")
        .bind(token_id).execute(admin).await.unwrap();
    sqlx::query("UPDATE checklist.identity_token_families SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(family_id).execute(admin).await.unwrap();
    assert_eq!(commands.begin(caller, issuer, PROJECT).await.unwrap_err().status, StatusCode::UNAUTHORIZED);

    sqlx::query("UPDATE checklist.identity_token_families SET revoked_at=NULL WHERE id=$1")
        .bind(family_id).execute(admin).await.unwrap();
}

async fn assert_continuity_latch_fails_closed(
    admin: &PgPool, commands: &ObjectCommands, caller: &Caller<'_>, issuer: &Issuer<'_>,
    identity: Identity,
) {
    sqlx::query("UPDATE checklist.installation SET incarnation=$1 WHERE singleton")
        .bind(Uuid::new_v4()).execute(admin).await.unwrap();
    assert_eq!(commands.begin(caller, issuer, PROJECT).await.unwrap_err().code, "STORE_CONTINUITY_UNPROVED");

    // Once ContinuityUnproved latches Primary::block(), subsequent begins must stay
    // fenced with STORE_FENCED (HTTP 503) even if the database reports matching identity.
    sqlx::query("UPDATE checklist.installation SET incarnation=$1 WHERE singleton")
        .bind(identity.incarnation).execute(admin).await.unwrap();
    let fenced = commands.begin(caller, issuer, PROJECT).await.unwrap_err();
    assert_eq!((fenced.status, fenced.code.as_str()), (StatusCode::SERVICE_UNAVAILABLE, "STORE_FENCED"));
    assert_zero_object_writes(admin).await;
}

async fn assert_block_primary_fails_closed(
    admin: &PgPool, pool: PgPool, identity: Identity, owner_wire: &str,
) {
    let (store, service, commands) = build_commands(pool, identity);
    let inflight_caller = Caller::from_access(&service, owner_wire).await.unwrap();
    let inflight_issuer = inflight_caller.issuer("attachment_read", true);
    store.block_primary();
    let fenced = commands.begin(&inflight_caller, &inflight_issuer, PROJECT).await.unwrap_err();
    assert_eq!((fenced.status, fenced.code.as_str()), (StatusCode::SERVICE_UNAVAILABLE, "STORE_FENCED"));
    assert_zero_object_writes(admin).await;
}

#[tokio::test]
async fn object_commands_begin_authenticates_on_same_tx_without_pool_deadlock() {
    let Ok(dsn) = std::env::var("CHECKLIST_TEST_DATABASE_URL").or_else(|_| std::env::var("DATABASE_URL")) else {
        eprintln!("same_tx_auth_tests skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    let base = PgConnectOptions::from_str(&dsn).expect("valid PG URL");
    assert_eq!(base.get_host(), "127.0.0.1", "disposable loopback PG only");
    let (opts, admin) = open_migrated_db(&base).await;
    let identity = Identity { server_id: Uuid::new_v4(), incarnation: Uuid::new_v4() };
    Store::initialize(&admin, identity, InitialMode::Writable).await.unwrap();
    let (family_id, token_id, owner_wire) = seed_project_and_owner(&admin, identity).await;
    let agent_wire = seed_agent(&admin, identity).await;

    // A 1-connection pool guarantees any second checkout inside ObjectCommands::begin deadlocks.
    let single_pool = PgPoolOptions::new().max_connections(1).acquire_timeout(Duration::from_secs(2))
        .connect_with(opts).await.unwrap();
    let (_store, service, commands) = build_commands(single_pool.clone(), identity);

    let owner_caller = Caller::from_access(&service, &owner_wire).await.unwrap();
    let owner_issuer = owner_caller.issuer("attachment_read", false);
    commands.begin(&owner_caller, &owner_issuer, PROJECT).await
        .expect("owner begin must not check out a second pool connection").commit().await.unwrap();

    let agent_caller = Caller::from_access(&service, &agent_wire).await.unwrap();
    let agent_issuer = agent_caller.issuer("attachment_read", false);
    commands.begin(&agent_caller, &agent_issuer, PROJECT).await
        .expect("agent begin must not check out a second pool connection").commit().await.unwrap();

    assert_block_primary_fails_closed(&admin, single_pool, identity, &owner_wire).await;
    assert_revocations_fail_closed(&admin, &commands, &owner_caller, &owner_issuer, (family_id, token_id)).await;
    assert_continuity_latch_fails_closed(&admin, &commands, &owner_caller, &owner_issuer, identity).await;
}
