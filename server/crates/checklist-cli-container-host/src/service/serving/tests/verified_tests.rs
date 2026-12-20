//! CL-791 (CL-742 review advice A3): `Sessions::verified` runs one fresh recheck after an
//! operating error that did not latch, and none after a refusal of the channel.

use super::*;
use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicUsize, Ordering},
};

/// Run `Sessions::verified` once on a fixture channel whose rechecks answer `outcomes` in
/// turn (then pass). Returns its outcome, how many rechecks ran and whether the host
/// still recovers.
async fn verified(outcomes: Vec<Result<(), Refusal>>) -> (Result<(), Refusal>, usize, bool) {
    let fixture = Fixture::new();
    let serving = fixture.channel(APPROVED, false, false);
    let runs = Arc::new(AtomicUsize::new(0));
    let (counted, pending) = (Arc::clone(&runs), Mutex::new(outcomes.into_iter()));
    let recheck = move || {
        counted.fetch_add(1, Ordering::SeqCst);
        let mut pending = pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending.next().unwrap_or(Ok(()))
    };
    let supervisor = Supervisor::new(recheck, RECHECK_BOUND, false);
    let (issuers, registry) = (Issuers::new(&fixture.dir), Registry::default());
    let host = sessions(&serving, (&issuers, &registry), supervisor, || false);
    let outcome = host.verified().await;
    (outcome, runs.load(Ordering::SeqCst), host.recovers())
}

#[tokio::test]
async fn an_unlatched_operating_error_gets_one_fresh_recheck() {
    let once = verified(vec![Err(Refusal::Unavailable)]).await;
    assert_eq!(once, (Ok(()), 2, true), "the fresh recheck passed");
    let twice = verified(vec![Err(Refusal::Unavailable); 2]).await;
    assert_eq!(
        twice,
        (Err(Refusal::Unavailable), 2, true),
        "only one retry"
    );
}

#[tokio::test]
async fn a_refusal_of_the_channel_fails_at_once() {
    for refusal in [Refusal::ExtraHolder, Refusal::UnknownProcess] {
        let outcome = verified(vec![Err(refusal)]).await;
        assert_eq!(outcome, (Err(refusal), 1, false), "{}", refusal.code());
    }
}
