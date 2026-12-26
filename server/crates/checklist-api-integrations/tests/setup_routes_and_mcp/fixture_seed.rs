//! Database project, owner P-256 key, agent, and orchestrator seeding for `CL-751` tests.

use checklist_api_integrations::commands::INTEGRATION_COMMAND_NAMES;
use checklist_api_integrations::queries::INTEGRATION_QUERY_NAMES;
use checklist_domain::identity::{Digest, PublicKey, encode_secret};
use checklist_store_core::Identity;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub(crate) const VERIFIER_KEY: [u8; 32] = [73u8; 32];

pub(crate) fn all_integration_caps() -> Vec<&'static str> {
    INTEGRATION_QUERY_NAMES
        .iter()
        .chain(INTEGRATION_COMMAND_NAMES.iter())
        .copied()
        .filter(|n| *n != "integration_links_resume")
        .collect()
}

pub(crate) async fn seed_project(pool: &PgPool, id: &str, name: &str, prefix: &str, rules: &str) {
    let mut tx = pool.begin().await.unwrap();
    let stmt = "WITH p AS (
        INSERT INTO checklist.projects
            (id, revision, name, key_prefix, agent_rule_changes, policy_revision,
             taxonomy_revision, settings_revision, context_revision, closed_days,
             next_ticket_number, next_epic_number, next_triage_number,
             created_at, updated_at, details)
        VALUES ($1, 1, $2, $3, $4, 1, 1, 1, 1, 30, 1, 1, 1, now(), now(), '{}'::jsonb)
    ), rf AS (
        INSERT INTO checklist.project_removal_fences VALUES ($1, 0)
    ), wf AS (
        INSERT INTO checklist.project_work_fences VALUES ($1)
    )
    INSERT INTO checklist.statuses
        (project_id, id, revision, name, category, sort_order, retired, updated_at)
    SELECT $1, $1 || '-st-' || u.k, 1, u.label, u.cat, u.ord::bigint, false, now()
    FROM UNNEST($5::text[], $6::text[], $7::text[]) WITH ORDINALITY AS u(k, label, cat, ord)";
    sqlx::query(stmt)
        .bind(id)
        .bind(name)
        .bind(prefix)
        .bind(rules)
        .bind(&["q", "a", "d", "c"][..])
        .bind(&["Queued", "In progress", "Done", "Canceled"][..])
        .bind(&["queued", "active", "done", "canceled"][..])
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

pub(crate) async fn seed_owner_with_key(
    pool: &PgPool,
    identity: Identity,
    device_id: &str,
    principal: &str,
    projects: &[&str],
) -> (String, EcdsaKeyPair) {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let keypair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let pub_key = PublicKey::from_sec1(keypair.public_key().as_ref()).unwrap();
    let fp = pub_key.fingerprint();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.issuer_bindings(id, principal, kind, generation, created_at)
         VALUES($1, $2, 'owner_device', 1, statement_timestamp())",
    )
    .bind(device_id)
    .bind(principal)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.issuer_keys(issuer_id, generation, purpose, public_key, fingerprint)
         VALUES($1, 1, 'owner_signing', $2, $3)",
    )
    .bind(device_id)
    .bind(pub_key.as_bytes())
    .bind(fp.as_bytes())
    .execute(&mut *tx)
    .await
    .unwrap();
    for pid in projects {
        sqlx::query(
            "INSERT INTO checklist.project_grants(project_id, issuer_id, generation, workspace_id, capabilities)
             VALUES($1, $2, 1, NULL, '[]'::jsonb)",
        )
        .bind(pid)
        .bind(device_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    let token = insert_access_token(&mut tx, identity, device_id, "owner").await;
    tx.commit().await.unwrap();
    (token, keypair)
}

struct AgentRow<'a> {
    machine: String,
    session_id: &'a str,
    ws: String,
    project_id: &'a str,
    root_fp: Digest,
    caps: Value,
}

pub(crate) async fn seed_agent(
    pool: &PgPool,
    identity: Identity,
    session_id: &str,
    project_id: &str,
    caps: &[&str],
) -> String {
    let ws = format!("{session_id}-ws");
    let row = AgentRow {
        machine: format!("{session_id}-m"),
        session_id,
        root_fp: Digest::hash(ws.as_bytes()),
        ws,
        project_id,
        caps: json!(caps),
    };
    let mut tx = pool.begin().await.unwrap();
    insert_machine_rows(&mut tx, &row).await;
    insert_session_rows(&mut tx, &row).await;
    let token = insert_access_token(&mut tx, identity, session_id, "agent").await;
    tx.commit().await.unwrap();
    token
}

async fn insert_machine_rows(tx: &mut PgConnection, r: &AgentRow<'_>) {
    let sql = "WITH ib AS (
        INSERT INTO checklist.issuer_bindings(id, principal, kind, generation, created_at)
        VALUES ($1, $1, 'machine', 1, now()), ($2, $2, 'agent_session', 1, now())
    ), m AS (
        INSERT INTO checklist.identity_machines(issuer_id, providers) VALUES ($1, '[\"codex\"]')
    ), w AS (
        INSERT INTO checklist.workspace_grants
            (id, project_id, machine_id, revision, root_ref, root_fingerprint, binding_scope, permission)
        VALUES ($3, $4, $1, 1, 'root', $5, $3, 'write')
    ), wc AS (
        INSERT INTO checklist.identity_workspace_capabilities(workspace_id, capabilities) VALUES ($3, $6)
    )
    INSERT INTO checklist.project_grants(project_id, issuer_id, generation, workspace_id, capabilities)
    VALUES ($4, $1, 1, NULL, $6), ($4, $2, 1, $3, $6)";
    sqlx::query(sql)
        .bind(&r.machine)
        .bind(r.session_id)
        .bind(&r.ws)
        .bind(r.project_id)
        .bind(r.root_fp.as_bytes())
        .bind(&r.caps)
        .execute(&mut *tx)
        .await
        .unwrap();
}

async fn insert_session_rows(tx: &mut PgConnection, r: &AgentRow<'_>) {
    let att = json!({
        "provider": "codex", "native_installation": "test-inst", "conversation": r.session_id,
        "subagent": null, "parent_session": null, "workspace_id": r.ws, "root_ref": "root",
        "root_fingerprint": r.root_fp, "binding_scope": r.ws, "roles": ["worker"],
        "capabilities": r.caps,
    });
    let sql = "WITH s AS (
        INSERT INTO checklist.sessions
            (id, revision, principal, machine_id, provider, native_installation,
             native_conversation_id, authorization_generation, state)
        VALUES ($1, 1, $1, $2, 'codex', 'test-inst', $1, 1, 'active')
    ), sp AS (
        INSERT INTO checklist.session_projects
            (project_id, session_id, workspace_id, generation, status, inbox_ordinal)
        VALUES ($3, $1, $4, 1, 'active', 0)
    )
    INSERT INTO checklist.identity_broker_sessions
        (session_id, machine_generation, workspace_id, workspace_revision, machine_grant_generation, attestation)
    VALUES ($1, 1, $4, 1, 1, $5)";
    sqlx::query(sql)
        .bind(r.session_id)
        .bind(&r.machine)
        .bind(r.project_id)
        .bind(&r.ws)
        .bind(&att)
        .execute(&mut *tx)
        .await
        .unwrap();
}

pub(crate) async fn designate_orchestrator(
    pool: &PgPool,
    identity: Identity,
    owner_device: &str,
    session_id: &str,
    home_project: &str,
) {
    let (proof_id, desig_id, grant_id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.owner_proofs(
             challenge_id, device_id, device_generation, principal, command_id, action,
             project_id, incarnation, payload_digest, key_fingerprint, signature,
             signed_envelope, admitted_at
         ) VALUES (
             $1, $2, 1, 'owner:chris', $3, 'orchestrator_designate',
             NULL, $4, decode(repeat('11', 32), 'hex'), decode(repeat('22', 32), 'hex'),
             decode(repeat('33', 64), 'hex'), '{}'::jsonb, clock_timestamp()
         )",
    )
    .bind(proof_id)
    .bind(owner_device)
    .bind(Uuid::new_v4())
    .bind(identity.incarnation)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.orchestrator_designations(
             id, generation, revision, home_project_id, session_id, session_generation,
             binding_scope, owner_proof_id, current, authorized_at
         ) VALUES ($1, 1, 1, $2, $3, 1, $4, $5, true, clock_timestamp())",
    )
    .bind(desig_id)
    .bind(home_project)
    .bind(session_id)
    .bind(format!("{session_id}-ws"))
    .bind(proof_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.orchestrator_head(singleton, revision, grant_id, current_designation_id)
         VALUES (true, 1, $1, $2)
         ON CONFLICT (singleton) DO UPDATE
           SET revision = checklist.orchestrator_head.revision + 1,
               current_designation_id = EXCLUDED.current_designation_id",
    )
    .bind(grant_id)
    .bind(desig_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn insert_access_token(
    tx: &mut PgConnection,
    identity: Identity,
    issuer_id: &str,
    audience: &str,
) -> String {
    let family_id = Uuid::new_v4();
    let token_id = Uuid::new_v4();
    let secret_digest = Digest::hash(token_id.as_bytes());
    let secret = secret_digest.as_bytes();
    let verifier = compute_token_verifier(identity, token_id, audience, secret);
    sqlx::query(
        "INSERT INTO checklist.identity_token_families(id, issuer_id, incarnation, authority_epoch)
         VALUES($1, $2, $3, 1)",
    )
    .bind(family_id)
    .bind(issuer_id)
    .bind(identity.incarnation)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.auth_tokens(
             id, family_id, issuer_id, issuer_generation, audience, kind,
             verifier, verifier_version, expires_at, absolute_expires_at
         ) VALUES (
             $1, $2, $3, 1, $4, 'access', $5, 1,
             clock_timestamp() + interval '10 min', clock_timestamp() + interval '1 hour'
         )",
    )
    .bind(token_id)
    .bind(family_id)
    .bind(issuer_id)
    .bind(audience)
    .bind(verifier.as_bytes())
    .execute(&mut *tx)
    .await
    .unwrap();
    format!("{audience}.access.{token_id}.{}", encode_secret(secret))
}

fn compute_token_verifier(
    identity: Identity,
    token_id: Uuid,
    audience: &str,
    secret: &[u8],
) -> Digest {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &VERIFIER_KEY);
    let mut ctx = ring::hmac::Context::with_key(&key);
    for chunk in [
        b"checklist:identity:verifier:v1\0".as_slice(),
        identity.server_id.as_bytes(),
        identity.incarnation.as_bytes(),
        token_id.as_bytes(),
        format!("token:{audience}:access\0").as_bytes(),
        secret,
    ] {
        ctx.update(chunk);
    }
    Digest::from_slice(ctx.sign().as_ref()).unwrap()
}
