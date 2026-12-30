use super::promotion::RollbackDecision;
use super::promotion::fence_for_rollback;
use super::*;
use crate::base::fixture::recover_fenced;
use checklist_store_activity_service::events::{Position, bootstrap_events, read_events};
use checklist_store_admission::promotion::{
    RecoveryFence, allow_recovery_enrollment, reject_unproved_switch, reopen_recovered,
};

fn alternate_case(index: usize, character: char) -> char {
    if index.is_multiple_of(2) {
        character.to_ascii_uppercase()
    } else {
        character
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn same_uuid_concurrent_replays_have_one_commit_and_normalized_lookup() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let issued = store.mint_command(caller(1), &Policy).await.unwrap();
    let canonical = issued.command_id.to_string();
    let upper = canonical.to_uppercase();
    let mixed: String = canonical
        .chars()
        .enumerate()
        .map(|(index, character)| alternate_case(index, character))
        .collect();
    let braced = format!("{{{mixed}}}");
    let parsed: crate::admission::CommandId =
        "{550E8400-e29B-41d4-a716-446655440000}".parse().unwrap();
    assert_eq!(parsed.to_string(), "550e8400-e29b-41d4-a716-446655440000");
    let original = command(&braced, Some(&issued), METHOD);
    let retry = command(&canonical, Some(&issued), METHOD);
    let (first, second) = tokio::join!(
        store.submit(&original, &Policy, apply),
        store.submit(&retry, &Policy, apply),
    );
    let first = first.unwrap();
    assert_eq!(first, second.unwrap());
    assert_eq!(first.command_id, canonical);
    assert_eq!(fixture.applied().await, 1);
    assert_normalized_replays(
        &fixture,
        ReceiptSpellings {
            upper: &upper,
            braced: &braced,
            canonical: &canonical,
            issued: &issued,
            first: &first,
        },
    )
    .await;
    assert_revoked_replay(&fixture, &retry, &first, &braced).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn legacy_uuid_reserves_all_spellings_and_replays_only_proved_bindings() {
    let fixture = Fixture::open(identity(), &fresh_key(), InitialMode::Importing).await;
    let proof = fixture.stage().await;
    fixture.store.promote(proof).await.unwrap();
    let id = Uuid::new_v4();
    let uppercase = id.to_string().to_uppercase();
    let braced = format!("{{{uppercase}}}");
    sqlx::query("INSERT INTO checklist.legacy_command_ids VALUES ($1)")
        .bind(id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.commands
            (principal,command_id,project_id,method,legacy_digest,state,result,semantic_committed)
         VALUES ('legacy:worker',$1,$2,$3,'swift-fixture','succeeded','{}',true)",
    )
    .bind(&uppercase)
    .bind(PROJECT)
    .bind(METHOD)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let mut request = command(&braced, None, METHOD);
    request.legacy_digest = Some("swift-fixture");
    error(
        fixture.store.submit(&request, &Policy, apply).await,
        "COMMAND_ADMISSION_REQUIRED",
    );
    error(
        fixture
            .store
            .command_status(caller(1), PROJECT_SCOPE, &braced, &Policy)
            .await,
        "NOT_FOUND",
    );
    assert_proved_legacy_binding(&fixture, proof, request, &uppercase, &braced).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn switch_missing_lost_reply_and_published_watermark_requires_recovery() {
    let identity = identity();
    let key = fresh_key();
    let source = Fixture::open(identity, &key, InitialMode::Writable).await;
    let candidate = Fixture::open(identity, &key, InitialMode::Writable).await;
    let pending = source.store.mint_command(caller(1), &Policy).await.unwrap();
    let id = pending.command_id.to_string();
    let event_id = Uuid::new_v4();
    // Commit, then deliberately discard the original result.
    source
        .store
        .submit(&command(&id, Some(&pending), METHOD), &Policy, async |db| {
            let mut work = apply(db).await?;
            work.events
                .push(event(event_id, json!({"synthetic": true})));
            Ok(work)
        })
        .await
        .unwrap();
    let (published, _) = bootstrap_events(
        &source.store.primary,
        caller(1),
        PROJECT_SCOPE,
        &Policy,
        async |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(published.sequence, 1);
    assert_eq!(source.applied().await, 1);
    assert_eq!(candidate.applied().await, 0);
    let contains_receipt: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.commands WHERE command_id = $1)
             OR EXISTS (SELECT FROM checklist.legacy_command_ids WHERE command_id = $2)",
    )
    .bind(&id)
    .bind(pending.command_id.as_uuid())
    .fetch_one(&candidate.pool)
    .await
    .unwrap();
    assert!(!contains_receipt);
    // Even a misleading allocator head is insufficient. The event is absent.
    sqlx::query("UPDATE checklist.installation SET event_head = $1")
        .bind(published.sequence)
        .execute(&candidate.pool)
        .await
        .unwrap();
    error(
        reject_unproved_switch(&source.store.primary, &candidate.pool).await,
        "STORE_CONTINUITY_UNPROVED",
    );
    error(
        source.store.mint_command(caller(1), &Policy).await,
        "STORE_FENCED",
    );
    error(
        candidate.store.mint_command(caller(1), &Policy).await,
        "STORE_FENCED",
    );
    let recovered = recover_switched_store(&source, &candidate, identity, &key).await;
    assert_switched_replays(&candidate, &recovered, published, &id, pending).await;
}

struct ReceiptSpellings<'a> {
    upper: &'a str,
    braced: &'a str,
    canonical: &'a str,
    issued: &'a Admission,
    first: &'a Receipt,
}
async fn assert_normalized_replays(fixture: &Fixture, input: ReceiptSpellings<'_>) {
    let ReceiptSpellings {
        upper,
        braced,
        canonical,
        issued,
        first,
    } = input;
    let store = &fixture.store;
    let lookup = store
        .command_status(caller(1), PROJECT_SCOPE, upper, &Policy)
        .await
        .unwrap();
    assert_eq!(lookup, *first);
    let proofless = store
        .submit(&command(braced, None, METHOD), &Policy, apply)
        .await
        .unwrap();
    assert_eq!(proofless, *first);
    let mut different = command(braced, None, METHOD);
    different.digest =
        CommandDigest::from_normalized(METHOD, Some(PROJECT), &json!({"edit":"different"}))
            .unwrap();
    error(
        store.submit(&different, &Policy, apply).await,
        "IDEMPOTENCY_CONFLICT",
    );
    let unminted = Uuid::new_v4().to_string();
    error(
        store
            .submit(&command(&unminted, Some(issued), METHOD), &Policy, apply)
            .await,
        "COMMAND_ADMISSION_REQUIRED",
    );
    let row: (i64, String) =
        sqlx::query_as("SELECT COUNT(*),MIN(command_id::text) FROM checklist.commands")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!((row.0, row.1.as_str()), (1, canonical));
}
async fn assert_revoked_replay(
    fixture: &Fixture,
    retry: &Command<'_>,
    first: &Receipt,
    braced: &str,
) {
    let store = &fixture.store;
    sqlx::query("UPDATE checklist.installation SET admission_mode = 'read_only'")
        .execute(&fixture.pool)
        .await
        .unwrap();
    error(store.mint_command(caller(1), &Policy).await, "STORE_FENCED");
    assert_eq!(&store.submit(retry, &Policy, apply).await.unwrap(), first);
    sqlx::query("UPDATE checklist.project_grants SET revoked_at = clock_timestamp()")
        .execute(&fixture.pool)
        .await
        .unwrap();
    error(
        store
            .command_status(caller(1), PROJECT_SCOPE, braced, &Policy)
            .await,
        "FORBIDDEN",
    );
    error(store.submit(retry, &Policy, apply).await, "FORBIDDEN");
}

async fn assert_proved_legacy_binding(
    fixture: &Fixture,
    proof: CutoverProof,
    mut request: Command<'_>,
    uppercase: &str,
    braced: &str,
) {
    sqlx::query(
        "INSERT INTO checklist.legacy_principal_bindings
         VALUES ($1,'legacy:worker',$2,'worker','fixture-proof')",
    )
    .bind(&proof.source_snapshot[..])
    .bind(ACTOR)
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        fixture
            .store
            .submit(&request, &Policy, apply)
            .await
            .unwrap()
            .command_id,
        uppercase
    );
    assert_eq!(
        fixture
            .store
            .command_status(caller(1), PROJECT_SCOPE, braced, &Policy)
            .await
            .unwrap()
            .outcome,
        ReceiptOutcome::HistoricalStatus {
            state: "succeeded".into()
        }
    );
    request.legacy_digest = Some("different");
    error(
        fixture.store.submit(&request, &Policy, apply).await,
        "COMMAND_ADMISSION_REQUIRED",
    );
    assert_eq!(fixture.applied().await, 0);
    assert_eq!(
        fence_for_rollback(&fixture.store.primary, proof)
            .await
            .unwrap(),
        RollbackDecision::SourceMayReopen
    );
}

async fn recover_switched_store(
    source: &Fixture,
    candidate: &Fixture,
    identity: Identity,
    key: &[u8; 32],
) -> Store {
    source.store.fence().await.unwrap();
    let approval = RecoveryFence { previous: identity };
    error(
        recover_fenced(
            &candidate.store,
            &approval,
            Uuid::new_v4(),
            AdmissionKey::new(key),
        )
        .await,
        "STORE_CONTINUITY_UNPROVED",
    );
    let recovered = recover_fenced(
        &candidate.store,
        &approval,
        Uuid::new_v4(),
        AdmissionKey::generate().unwrap(),
    )
    .await
    .unwrap();
    allow_recovery_enrollment(&recovered.primary, &approval)
        .await
        .unwrap();
    candidate.enroll(2).await;
    reopen_recovered(&recovered.primary, &approval)
        .await
        .unwrap();
    recovered
}

async fn assert_switched_replays(
    candidate: &Fixture,
    recovered: &Store,
    published: Position,
    id: &str,
    pending: Admission,
) {
    let new_scope = Scope::Project {
        id: PROJECT,
        grant_generation: 2,
    };
    error(
        read_events(
            &recovered.primary,
            caller(2),
            new_scope,
            published,
            &Policy,
            |_| true,
        )
        .await,
        "CURSOR_RESET",
    );
    error(
        recovered
            .command_status(caller(2), new_scope, id, &Policy)
            .await,
        "NOT_FOUND",
    );
    let new = recovered.mint_command(caller(2), &Policy).await.unwrap();
    for proof in [Some(&pending), None, Some(&new)] {
        let mut replay = command(id, proof, METHOD);
        replay.caller = caller(2);
        replay.scope = new_scope;
        error(
            recovered.submit(&replay, &Policy, apply).await,
            "COMMAND_ADMISSION_REQUIRED",
        );
    }
    let new_id = new.command_id.to_string();
    let mut fresh = command(&new_id, Some(&new), METHOD);
    fresh.caller = caller(2);
    fresh.scope = new_scope;
    recovered.submit(&fresh, &Policy, apply).await.unwrap();
    recovered.submit(&fresh, &Policy, apply).await.unwrap();
    assert_eq!(candidate.applied().await, 1);
}
