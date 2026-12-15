use super::super::pg_fixture::{PROJECT, PgFixture};
use super::super::*;
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::identity::{BoundReceiptQuery, ReceiptLocator};
use std::time::Duration;
use tokio::time::timeout;
use uuid::Uuid;

#[tokio::test]
async fn pg_operation_wait_enforces_revocation_and_owner_recovery() {
    let Some(fx) = PgFixture::open().await else {
        return;
    };
    let agent = "cl669-agent-revoke";
    let token = fx.seed_agent(agent, &["task_bulk_edit"]).await;
    let (cmd_id, op_id) = fx.enqueue_agent_op(&token, "task_bulk_edit").await;
    assert_wrong_project_and_grant_revoke(&fx, agent, &token, op_id).await;
    assert_token_revoke_fallback(&fx, agent, &token, op_id).await;
    assert_expired_receipt(&fx, agent, &token, &cmd_id, op_id).await;
    assert_owner_revoked_grant_recovery(&fx).await;
}

async fn assert_wrong_project_and_grant_revoke(
    fx: &PgFixture,
    agent: &str,
    token: &str,
    op_id: Uuid,
) {
    let before = fx.tx_count();
    let wrong = fx
        .service
        .read_bound_receipt(
            BoundReceiptQuery {
                access: token,
                locator: ReceiptLocator::Operation(op_id),
                project_hint: Some("other-project"),
            },
            agent_actions,
            || {},
        )
        .await
        .err()
        .unwrap();
    assert_eq!(fx.tx_count() - before, 1);
    assert!(matches!(wrong.error, AuthError::Store(Error::NotFound)));

    let wait_before = fx.tx_count();
    let waiter = fx.spawn_wait(token, op_id, Duration::from_secs(10));
    fx.wait_for_tx_count(wait_before + 2).await;
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1,capabilities='[]'::jsonb
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(agent)
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query("SELECT pg_notify('checklist_changes','')")
        .execute(&fx.pool)
        .await
        .unwrap();
    let (err, _) = timeout(Duration::from_secs(2), waiter)
        .await
        .expect("revoked capability wait must fail promptly")
        .unwrap();
    assert!(
        matches!(err, Err(AuthError::Store(Error::Unauthorized))),
        "expected Unauthorized after capability removal, got: {err:?}"
    );
}

async fn assert_token_revoke_fallback(fx: &PgFixture, agent: &str, token: &str, op_id: Uuid) {
    sqlx::query(
        "UPDATE checklist.project_grants SET capabilities='[\"task_bulk_edit\"]'::jsonb
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(agent)
    .execute(&fx.pool)
    .await
    .unwrap();
    let wait_before = fx.tx_count();
    let waiter = fx.spawn_wait(token, op_id, Duration::from_secs(10));
    fx.wait_for_tx_count(wait_before + 2).await;
    sqlx::query("UPDATE checklist.auth_tokens SET revoked_at=clock_timestamp() WHERE issuer_id=$1")
        .bind(agent)
        .execute(&fx.pool)
        .await
        .unwrap();
    let (err, _) = timeout(Duration::from_secs(4), waiter)
        .await
        .expect("revoked token wait must fail on bounded fallback")
        .unwrap();
    assert!(matches!(err, Err(AuthError::Unauthenticated)));
}

async fn assert_expired_receipt(
    fx: &PgFixture,
    agent: &str,
    token: &str,
    cmd_id: &str,
    op_id: Uuid,
) {
    sqlx::query("UPDATE checklist.auth_tokens SET revoked_at=NULL WHERE issuer_id=$1")
        .bind(agent)
        .execute(&fx.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.commands SET state='expired',replay_until=clock_timestamp()-interval '1 min'
         WHERE principal=$1 AND command_id=$2",
    )
    .bind(agent)
    .bind(cmd_id)
    .execute(&fx.pool)
    .await
    .unwrap();
    let (expired, _) = fx
        .registry
        .await_receipt(
            token,
            ReceiptLocator::Operation(op_id),
            Some(PROJECT),
            None,
            None,
        )
        .await;
    assert!(matches!(
        expired,
        Err(AuthError::Store(Error::ResultExpired))
    ));
}

async fn assert_owner_revoked_grant_recovery(fx: &PgFixture) {
    let owner_a = fx.seed_owner("owner-dev-a", "owner-principal", false).await;
    let owner_b = fx.seed_owner("owner-dev-b", "owner-principal", true).await;
    let cmd = seed_owner_command(fx).await;
    let locator = ReceiptLocator::Command(cmd.to_string().parse().unwrap());
    let (res_a, proof_a) = fx
        .registry
        .await_receipt(&owner_a, locator, Some(PROJECT), None, None)
        .await;
    assert!(proof_a.is_some());
    assert!(matches!(
        res_a,
        Err(AuthError::Store(Error::ReceiptUnavailable { command_id, cause }))
            if command_id == cmd.to_string() && matches!(*cause, Error::Unauthorized)
    ));
    let (res_b, proof_b) = fx
        .registry
        .await_receipt(&owner_b, locator, Some(PROJECT), None, None)
        .await;
    assert!(proof_b.is_none());
    assert!(matches!(res_b, Err(AuthError::Store(Error::Unauthorized))));
}

async fn seed_owner_command(fx: &PgFixture) -> Uuid {
    let cmd = Uuid::new_v4();
    let mut tx = fx.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,
            admitted_at,terminal_at,replay_until,state,result,receipt_kind,semantic_committed)
         VALUES('owner-principal',$1,$2,'task_create',$4,$3,clock_timestamp(),clock_timestamp(),
            clock_timestamp()+interval '1 hour','succeeded','{\"ok\":true}'::jsonb,'command',true)",
    )
    .bind(cmd.to_string())
    .bind(PROJECT)
    .bind(fx.identity.incarnation)
    .bind(&[0_u8; 32][..])
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.owner_proofs(challenge_id,device_id,device_generation,principal,
            command_id,action,project_id,incarnation,payload_digest,key_fingerprint,signature,
            signed_envelope,admitted_at)
         VALUES($1,'owner-dev-a',1,'owner-principal',$2,'task_create',$3,$4,
            $5,$5,$6,'{}'::jsonb,clock_timestamp())",
    )
    .bind(Uuid::new_v4())
    .bind(cmd)
    .bind(PROJECT)
    .bind(fx.identity.incarnation)
    .bind(&[0_u8; 32][..])
    .bind(&[0_u8; 64][..])
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    cmd
}
