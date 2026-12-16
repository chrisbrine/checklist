//! CL-696: an operation lane finds each job's operation through the
//! operations primary key, and still claims only a job whose target is the
//! operation ID's exact text, as the text comparison did before.

use super::*;
use crate::base::Lane;
use crate::queues::{Job, enqueue_job};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn operation_lane_claims_only_exact_operation_targets() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    // The queued operation's job targets the canonical ID text. The jobs below
    // name the same operation in other spellings, or name none.
    let canonical = queued_operation(store).await.id.to_string();
    let (mut tx, _) = store.begin(Lane::Write).await.unwrap();
    for (key, target) in [
        ("upper", canonical.to_uppercase()),
        ("braced", format!("{{{canonical}}}")),
        ("bare", canonical.replace('-', "")),
        ("not-a-uuid", "operation-without-uuid".to_owned()),
        ("missing", Uuid::new_v4().to_string()),
    ] {
        let job = Job {
            kind: "operation",
            dedupe_key: key,
            project_id: None,
            machine_id: None,
            target_id: &target,
            target_generation: None,
        };
        enqueue_job(&mut tx, &job).await.unwrap();
    }
    tx.commit().await.unwrap();

    let other = store
        .admission
        .claim_operation_jobs(Uuid::new_v4(), &["other_method"], 16);
    assert!(other.await.unwrap().is_empty());
    let leases = store
        .admission
        .claim_operation_jobs(Uuid::new_v4(), &[METHOD], 16)
        .await
        .unwrap();
    let targets: Vec<&str> = leases
        .iter()
        .map(|lease| lease.target_id.as_str())
        .collect();
    assert_eq!(targets, [canonical.as_str()]);
}

async fn queued_operation(store: &Store) -> crate::admission::Operation {
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let wire_id = admit.command_id.to_string();
    let submission = command(&wire_id, Some(&admit), METHOD);
    operation(store.submit(&submission, &Policy, queue).await.unwrap())
}
