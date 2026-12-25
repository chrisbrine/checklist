use super::PROJECT;
use checklist_domain::identity::{Digest, encode_secret};
use checklist_store_core::Identity;
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub(super) const VERIFIER: [u8; 32] = [73; 32];

pub(super) async fn seed_project(pool: &PgPool) {
    sqlx::query(
        "WITH proj AS (
            INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,
                policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
                next_ticket_number,next_epic_number,next_triage_number)
            VALUES ($1,1,'CL-669 Fixture','CLW','allowed',1,1,1,1,30,1,1,1)
            RETURNING id
         )
         INSERT INTO checklist.project_removal_fences(project_id) SELECT id FROM proj",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) async fn insert_agent(
    tx: &mut PgConnection,
    identity: Identity,
    id: &str,
    caps: &[&str],
) -> String {
    let (machine, workspace) = (format!("{id}-m"), format!("{id}-ws"));
    let root_fp = Digest::hash(workspace.as_bytes());
    let caps_json = json!(caps);
    let attestation = json!({
        "provider":"codex","native_installation":"test-inst","conversation":id,
        "subagent":null,"parent_session":null,"workspace_id":workspace,"root_ref":"root",
        "root_fingerprint":root_fp,"binding_scope":workspace,"roles":["worker"],"capabilities":caps_json,
    });
    let sql = "WITH issuers AS (
            INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
            VALUES($1,$1,'machine',1,statement_timestamp()),($2,$2,'agent_session',1,statement_timestamp())
        ), machine AS (
            INSERT INTO checklist.identity_machines(issuer_id,providers) VALUES($1,'[\"codex\"]')
        ), ws AS (
            INSERT INTO checklist.workspace_grants(id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
            VALUES($3,$4,$1,1,'root',$5,$3,'write')
        ), wscaps AS (
            INSERT INTO checklist.identity_workspace_capabilities(workspace_id,capabilities) VALUES($3,$6)
        ), grants AS (
            INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
            VALUES($4,$1,1,NULL,$6),($4,$2,1,$3,$6)
        ), sess AS (
            INSERT INTO checklist.sessions(id,revision,principal,machine_id,provider,
                native_installation,native_conversation_id,authorization_generation,state)
            VALUES($2,1,$2,$1,'codex','test-inst',$2,1,'active')
        ), sp AS (
            INSERT INTO checklist.session_projects(project_id,session_id,workspace_id,generation,status,inbox_ordinal)
            VALUES($4,$2,$3,1,'active',0)
        )
        INSERT INTO checklist.identity_broker_sessions(session_id,machine_generation,workspace_id,workspace_revision,machine_grant_generation,attestation)
        VALUES($2,1,$3,1,1,$7)";
    sqlx::query(sql)
        .bind(&machine)
        .bind(id)
        .bind(&workspace)
        .bind(PROJECT)
        .bind(root_fp.as_bytes())
        .bind(&caps_json)
        .bind(&attestation)
        .execute(&mut *tx)
        .await
        .unwrap();
    insert_access_token(tx, identity, id, "agent").await
}

pub(super) async fn insert_owner(
    tx: &mut PgConnection,
    identity: Identity,
    device_id: &str,
    principal: &str,
    grant: bool,
) -> String {
    sqlx::query(
        "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
         VALUES($1,$2,'owner_device',1,statement_timestamp())",
    )
    .bind(device_id)
    .bind(principal)
    .execute(&mut *tx)
    .await
    .unwrap();
    if grant {
        sqlx::query(
            "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
             VALUES($1,$2,1,NULL,'[]'::jsonb)",
        )
        .bind(PROJECT)
        .bind(device_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    insert_access_token(tx, identity, device_id, "owner").await
}

pub(super) async fn insert_access_token(
    tx: &mut PgConnection,
    identity: Identity,
    issuer_id: &str,
    audience: &str,
) -> String {
    let (family, token_id) = (Uuid::new_v4(), Uuid::new_v4());
    let secret: [u8; 32] = Digest::hash(token_id.as_bytes())
        .as_bytes()
        .try_into()
        .unwrap();
    let verifier = seal_token(identity, token_id, audience, &secret);
    sqlx::query(
        "WITH fam AS (
            INSERT INTO checklist.identity_token_families(id,issuer_id,incarnation,authority_epoch)
            VALUES($1,$2,$3,1) RETURNING id
         )
         INSERT INTO checklist.auth_tokens(id,family_id,issuer_id,issuer_generation,audience,kind,
             verifier,verifier_version,expires_at,absolute_expires_at)
         SELECT $4,fam.id,$2,1,$5,'access',$6,1,now()+interval '10 min',now()+interval '1 hour'
         FROM fam",
    )
    .bind(family)
    .bind(issuer_id)
    .bind(identity.incarnation)
    .bind(token_id)
    .bind(audience)
    .bind(verifier.as_bytes())
    .execute(&mut *tx)
    .await
    .unwrap();
    format!("{audience}.access.{token_id}.{}", encode_secret(&secret))
}

fn seal_token(identity: Identity, token: Uuid, audience: &str, secret: &[u8; 32]) -> Digest {
    let mut payload = Vec::with_capacity(128);
    payload.extend_from_slice(b"checklist:identity:verifier:v1\0");
    payload.extend_from_slice(identity.server_id.as_bytes());
    payload.extend_from_slice(identity.incarnation.as_bytes());
    payload.extend_from_slice(token.as_bytes());
    payload.extend_from_slice(format!("token:{audience}:access\0").as_bytes());
    payload.extend_from_slice(secret);
    let mut ipad = [0x36_u8; 64];
    let mut opad = [0x5c_u8; 64];
    for (idx, byte) in VERIFIER.iter().enumerate() {
        ipad[idx] ^= byte;
        opad[idx] ^= byte;
    }
    let mut first = ipad.to_vec();
    first.extend_from_slice(&payload);
    let mut second = opad.to_vec();
    second.extend_from_slice(Digest::hash(&first).as_bytes());
    Digest::hash(&second)
}
