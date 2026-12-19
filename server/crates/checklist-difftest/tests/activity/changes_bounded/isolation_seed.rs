//! Fixture seeding helpers for CL-716 cross-project repeated-ID and visibility isolation tests.

use super::harness::{BoundedEnv, SeedEvent, append_seed_events};
use crate::identity_fixture::PROJECT;
use serde_json::json;
use sqlx::PgPool;

pub(super) const PROJ_A: &str = PROJECT;
pub(super) const PROJ_B: &str = "cl716-iso-b";
pub(super) const SHARED_TASK: &str = "shared-task-id";
pub(super) const SHARED_TRIAGE: &str = "shared-triage-id";
pub(super) const SHARED_MSG: &str = "shared-msg-id";
pub(super) const SHARED_CONV: &str = "shared-conv-id";
pub(super) const SHARED_CONV_MSG: &str = "shared-conv-msg-id";

pub(super) async fn seed_two_projects_with_repeated_ids(env: &BoundedEnv) {
    let pool = &env.fixture.pool;
    for (proj, prefix, title, triage_name) in [
        (PROJ_A, "PA", "Alpha Rocket", "Alpha Triage"),
        (PROJ_B, "PB", "Beta Submarine", "Beta Triage"),
    ] {
        seed_project_entities(pool, proj, prefix, title, triage_name).await;
        seed_worker_links(pool, proj, &env.worker_a.issuer_id).await;
        if proj != PROJ_A {
            env.grant_project(proj, &env.worker_a).await;
            env.grant_project(proj, &env.worker_b).await;
            crate::identity_fixture::grant_owner_project(pool, proj).await;
        }
    }
    let inc = env.fixture.store.identity().incarnation;
    seed_shared_task_messages(pool, inc, &env.worker_a.issuer_id, &env.worker_b.issuer_id).await;
    seed_shared_conversations(pool, &env.worker_a.issuer_id, &env.worker_b.issuer_id).await;
    seed_isolation_events(pool, &env.worker_a.issuer_id, &env.worker_b.issuer_id).await;
}

async fn seed_project_entities(
    pool: &PgPool,
    proj: &str,
    prefix: &str,
    title: &str,
    triage_name: &str,
) {
    sqlx::query(
        "INSERT INTO checklist.projects
             (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,
              settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,
              next_triage_number)
         VALUES($1,1,$1,$2,'allowed',1,1,1,1,30,10,2,2)
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(proj)
    .bind(prefix)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'active',1,'Active','active',1)",
    )
    .bind(proj)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'shared-epic',$2,1,'Shared Epic')",
    )
    .bind(proj)
    .bind(format!("{prefix}-E1"))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES($1,$2,$3,1,'shared-epic','active',$4,'ready')",
    )
    .bind(proj)
    .bind(SHARED_TASK)
    .bind(format!("{prefix}-1"))
    .bind(title)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,$3,1,$4)",
    )
    .bind(proj)
    .bind(SHARED_TRIAGE)
    .bind(format!("{prefix}-T1"))
    .bind(triage_name)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_worker_links(pool: &PgPool, proj: &str, session: &str) {
    sqlx::query(
        "INSERT INTO checklist.attempts
             (project_id,id,revision,task_id,session_id,principal,phase,state,
              authorization_generation,started_at)
         VALUES($1,'shared-att',1,$2,$3,$3,'implementation','active',1,clock_timestamp())",
    )
    .bind(proj)
    .bind(SHARED_TASK)
    .bind(session)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations
             (project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
         VALUES($1,'shared-orch',1,$2,$3,1,'active',clock_timestamp())",
    )
    .bind(proj)
    .bind(SHARED_TRIAGE)
    .bind(session)
    .execute(pool)
    .await
    .unwrap();
}

async fn insert_delivery(pool: &PgPool, proj: &str, del_id: &str, msg_id: &str, recipient: &str) {
    sqlx::query(
        "INSERT INTO checklist.deliveries
             (project_id,id,revision,message_id,recipient_session_id,recipient_generation,
              recipient_role,state,external_outcome,created_at)
         VALUES($1,$2,1,$3,$4,1,'holder','queued','never_dispatched',clock_timestamp())",
    )
    .bind(proj)
    .bind(del_id)
    .bind(msg_id)
    .bind(recipient)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_shared_task_messages(
    pool: &PgPool,
    incarnation: uuid::Uuid,
    worker_a: &str,
    worker_b: &str,
) {
    let proof_id = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.owner_proofs
             (challenge_id,device_id,device_generation,principal,command_id,action,project_id,
              incarnation,payload_digest,key_fingerprint,signature,signed_envelope,admitted_at)
         VALUES($1,'owner-device',1,'fixture-owner',$2,'message_send',$3,$4,$5,$6,$7,'{}'::jsonb,clock_timestamp())",
    )
    .bind(proof_id)
    .bind(uuid::Uuid::new_v4())
    .bind(PROJ_A)
    .bind(incarnation)
    .bind(vec![11u8; 32])
    .bind(vec![12u8; 32])
    .bind(vec![13u8; 64])
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.messages
             (project_id,id,revision,task_id,author,author_kind,origin,owner_proof_id,kind,
              effective_audience,body,requires_action,pickup_pending,created_at)
         VALUES($1,$2,1,$3,'fixture-owner','owner','owner_verified',$4,'direction','all',
                'ALPHA_OWNER_DIRECTION',true,true,clock_timestamp())",
    )
    .bind(PROJ_A)
    .bind(SHARED_MSG)
    .bind(SHARED_TASK)
    .bind(proof_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.messages
             (project_id,id,revision,task_id,author,author_session_id,author_kind,origin,kind,
              effective_audience,body,requires_action,pickup_pending,created_at)
         VALUES($1,$2,1,$3,$4,$4,'worker','agent','note','all',
                'BETA_AGENT_NOTE',false,true,clock_timestamp())",
    )
    .bind(PROJ_B)
    .bind(SHARED_MSG)
    .bind(SHARED_TASK)
    .bind(worker_b)
    .execute(pool)
    .await
    .unwrap();
    insert_delivery(pool, PROJ_A, "del-a", SHARED_MSG, worker_a).await;
    insert_delivery(pool, PROJ_B, "del-b", SHARED_MSG, worker_a).await;
}

async fn seed_shared_conversations(pool: &PgPool, worker_a: &str, worker_b: &str) {
    for (proj, member, body, del_id) in [
        (PROJ_A, worker_a, "ALPHA_CONV_VISIBLE", "del-conv-a"),
        (PROJ_B, worker_b, "BETA_CONV_TOP_SECRET", "del-conv-b"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.conversations
                 (project_id,id,revision,owner_participant,created_at)
             VALUES($1,$2,1,false,clock_timestamp())",
        )
        .bind(proj)
        .bind(SHARED_CONV)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.conversation_participants
                 (project_id,conversation_id,session_id,generation)
             VALUES($1,$2,$3,1)",
        )
        .bind(proj)
        .bind(SHARED_CONV)
        .bind(member)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.messages
                 (project_id,id,revision,task_id,conversation_id,author,author_session_id,
                  author_kind,origin,kind,effective_audience,body,requires_action,pickup_pending,
                  created_at)
             VALUES($1,$2,1,$3,$4,$5,$5,'worker','agent','direct_message','holder',$6,false,false,
                    clock_timestamp())",
        )
        .bind(proj)
        .bind(SHARED_CONV_MSG)
        .bind(SHARED_TASK)
        .bind(SHARED_CONV)
        .bind(member)
        .bind(body)
        .execute(pool)
        .await
        .unwrap();
        insert_delivery(pool, proj, del_id, SHARED_CONV_MSG, worker_a).await;
    }
}

type EventSpec = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
    bool,
);

const BASE_SPECS: &[EventSpec] = &[
    (
        PROJ_A,
        SHARED_TASK,
        "task",
        "work_claimed",
        "project",
        None,
        false,
    ),
    (
        PROJ_B,
        SHARED_TASK,
        "task",
        "work_claimed",
        "project",
        None,
        false,
    ),
    (
        PROJ_A,
        SHARED_MSG,
        "message",
        "message_saved",
        "project",
        None,
        false,
    ),
    (
        PROJ_B,
        SHARED_MSG,
        "message",
        "message_saved",
        "project",
        None,
        false,
    ),
    (
        PROJ_A,
        SHARED_TRIAGE,
        "triage",
        "triage_member_added",
        "project",
        None,
        true,
    ),
    (
        PROJ_B,
        SHARED_TRIAGE,
        "triage",
        "triage_member_added",
        "project",
        None,
        true,
    ),
    (
        PROJ_A,
        SHARED_CONV_MSG,
        "message",
        "message_saved",
        "conversation",
        Some(SHARED_CONV),
        false,
    ),
    (
        PROJ_B,
        SHARED_CONV_MSG,
        "message",
        "message_saved",
        "conversation",
        Some(SHARED_CONV),
        false,
    ),
    (
        PROJ_A,
        SHARED_TASK,
        "task",
        "work_submitted",
        "owner",
        None,
        false,
    ),
];

fn build_isolation_events<'a>(worker_a: &'a str, worker_b: &'a str) -> Vec<SeedEvent<'a>> {
    let task_p = json!({"task_id": SHARED_TASK});
    let tri_p = json!({"triage_id": SHARED_TRIAGE});
    let mut out: Vec<SeedEvent<'a>> = BASE_SPECS
        .iter()
        .map(
            |&(proj, entity, ekind, kind, vis, vkey, is_triage)| SeedEvent {
                proj,
                entity,
                ekind,
                kind,
                vis,
                vkey,
                payload: if is_triage {
                    tri_p.clone()
                } else {
                    task_p.clone()
                },
            },
        )
        .collect();
    for (kind, target) in [
        ("review_recorded", worker_b),
        ("review_requested", worker_a),
    ] {
        out.push(SeedEvent {
            proj: PROJ_A,
            entity: SHARED_TASK,
            ekind: "task",
            kind,
            vis: "session",
            vkey: Some(target),
            payload: task_p.clone(),
        });
    }
    out
}

async fn seed_isolation_events(pool: &PgPool, worker_a: &str, worker_b: &str) {
    let entries = build_isolation_events(worker_a, worker_b);
    append_seed_events(pool, &entries).await;
}
