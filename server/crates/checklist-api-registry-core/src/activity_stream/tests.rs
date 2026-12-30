use super::frontier::{WakeAction, WakeFrontier, is_shutting_down};
use checklist_store_activity_service::activity::{ObservedEvents, StreamWakeScope};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, timeout},
};

fn scope(epoch: i64, position: i64, watched: Option<&[&str]>) -> StreamWakeScope {
    StreamWakeScope {
        epoch,
        head: position,
        position,
        watched_projects: watched.map(|items| items.iter().map(|s| (*s).to_owned()).collect()),
        observed_batch: None,
    }
}

#[test]
fn frontier_skips_unrelated_projects_and_unchanged_head_wakes() {
    let frontier = Arc::new(WakeFrontier::default());
    let proj_a = scope(1, 100, Some(&["proj-a"]));
    let proj_b = scope(1, 100, Some(&["proj-b"]));
    let owner = scope(1, 100, None);

    let woke_at = Instant::now();
    let WakeAction::Probe(leader) = frontier.begin_wake(woke_at, &proj_a) else {
        panic!("first waiter should become leader");
    };
    assert!(matches!(
        frontier.begin_wake(woke_at, &proj_b),
        WakeAction::Wait(_)
    ));

    // Record an event strictly for proj-b.
    let observed = StreamWakeScope {
        epoch: 1,
        head: 101,
        position: 101,
        watched_projects: Some(vec!["proj-a".to_owned()]),
        observed_batch: Some(ObservedEvents {
            epoch: 1,
            after: 100,
            head: 101,
            has_global: false,
            projects: vec!["proj-b".to_owned()],
        }),
    };
    frontier.record(Instant::now(), &observed);
    drop(leader);

    assert!(frontier.can_skip(woke_at, &proj_a));
    assert!(!frontier.can_skip(woke_at, &proj_b));
    assert!(!frontier.can_skip(woke_at, &owner));

    // A global event (project_id = None) wakes all scoped streams.
    let woke_global = Instant::now();
    let global = StreamWakeScope {
        epoch: 1,
        head: 102,
        position: 102,
        watched_projects: None,
        observed_batch: Some(ObservedEvents {
            epoch: 1,
            after: 101,
            head: 102,
            has_global: true,
            projects: Vec::new(),
        }),
    };
    frontier.record(Instant::now(), &global);
    assert!(!frontier.can_skip(woke_global, &proj_a));
    assert!(!frontier.can_skip(woke_global, &proj_b));
}

#[test]
fn frontier_skips_job_only_wakes_when_head_does_not_advance() {
    let frontier = Arc::new(WakeFrontier::default());
    let stream_scope = scope(2, 50, Some(&["proj-a"]));
    let owner_scope = scope(2, 50, None);
    let woke_at = Instant::now();

    let WakeAction::Probe(leader) = frontier.begin_wake(woke_at, &stream_scope) else {
        panic!("expected leader probe");
    };
    let unchanged = StreamWakeScope {
        epoch: 2,
        head: 50,
        position: 50,
        watched_projects: Some(vec!["proj-a".to_owned()]),
        observed_batch: Some(ObservedEvents {
            epoch: 2,
            after: 50,
            head: 50,
            has_global: false,
            projects: Vec::new(),
        }),
    };
    frontier.record(Instant::now(), &unchanged);
    drop(leader);

    assert!(frontier.can_skip(woke_at, &stream_scope));
    assert!(frontier.can_skip(woke_at, &owner_scope));
}

#[tokio::test]
async fn coordinate_wake_closes_cleanly_on_shutdown() {
    use super::frontier::{WaitOutcome, coordinate_wake};
    assert!(!is_shutting_down(None));
    let frontier = Arc::new(WakeFrontier::default());
    let stream_scope = scope(1, 10, Some(&["proj-a"]));
    let (_wake_tx, wake_rx) = watch::channel(());
    let (shut_tx, shut_rx) = watch::channel(false);
    let mut wake = Some(wake_rx);
    let mut shut = Some(shut_rx);
    let _ = shut_tx.send(true);
    let outcome = timeout(
        Duration::from_millis(200),
        coordinate_wake(
            &frontier,
            Instant::now(),
            &stream_scope,
            &mut wake,
            &mut shut,
            Instant::now() + Duration::from_secs(15),
        ),
    )
    .await
    .expect("shutdown must cancel wake coalescing immediately");
    assert!(matches!(outcome, WaitOutcome::Close));
}

fn observed_project_batch(after: i64, head: i64, project: &str) -> StreamWakeScope {
    StreamWakeScope {
        epoch: 1,
        head,
        position: head,
        watched_projects: Some(vec!["proj-a".to_owned()]),
        observed_batch: Some(ObservedEvents {
            epoch: 1,
            after,
            head,
            has_global: false,
            projects: vec![project.to_owned()],
        }),
    }
}

#[tokio::test]
async fn follower_wakes_immediately_when_leader_drops_before_poll() {
    let frontier = Arc::new(WakeFrontier::default());
    let proj_a = scope(1, 200, Some(&["proj-a"]));
    let proj_b = scope(1, 200, Some(&["proj-b"]));
    let woke_at = Instant::now();

    // Leader starts, follower receives Wait handle, leader records and drops
    // BEFORE the follower ever constructs or polls wait_for (TOCTOU window).
    let WakeAction::Probe(leader) = frontier.begin_wake(woke_at, &proj_a) else {
        panic!("first waiter should become leader");
    };
    let WakeAction::Wait(mut done) = frontier.begin_wake(woke_at, &proj_b) else {
        panic!("second waiter should wait on leader");
    };
    frontier.record(Instant::now(), &observed_project_batch(200, 201, "proj-b"));
    drop(leader);

    let finished = timeout(
        Duration::from_millis(50),
        done.wait_for(|finished| *finished),
    )
    .await
    .expect("late-polled follower must wake immediately after LeaderGuard drop");
    assert!(finished.is_ok());
    assert!(!frontier.can_skip(woke_at, &proj_b));
    assert!(frontier.can_skip(woke_at, &proj_a));
}

#[tokio::test]
async fn coordinate_wake_wakes_followers_before_heartbeat_on_leader_finish() {
    use super::frontier::{WaitOutcome, coordinate_wake};
    let frontier = Arc::new(WakeFrontier::default());
    let proj_a = scope(1, 201, Some(&["proj-a"]));
    let proj_b = scope(1, 201, Some(&["proj-b"]));
    let woke_at = Instant::now();
    let WakeAction::Probe(leader) = frontier.begin_wake(woke_at, &proj_a) else {
        panic!("first waiter should become leader");
    };
    let (_tx_a, rx_a) = watch::channel(());
    let (_tx_b, rx_b) = watch::channel(());
    let (mut wake_a, mut wake_b) = (Some(rx_a), Some(rx_b));
    let (mut shut_a, mut shut_b) = (None, None);
    let heartbeat = Instant::now() + Duration::from_secs(15);
    let wait_a = coordinate_wake(
        &frontier,
        woke_at,
        &proj_a,
        &mut wake_a,
        &mut shut_a,
        heartbeat,
    );
    let wait_b = coordinate_wake(
        &frontier,
        woke_at,
        &proj_b,
        &mut wake_b,
        &mut shut_b,
        heartbeat,
    );
    let frontier_bg = frontier.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        frontier_bg.record(Instant::now(), &observed_project_batch(201, 202, "proj-b"));
        drop(leader);
    });
    let (out_a, out_b) = timeout(Duration::from_millis(200), async {
        tokio::join!(wait_a, wait_b)
    })
    .await
    .expect("followers must wake immediately when leader finishes");
    assert!(matches!(out_a, WaitOutcome::Continue));
    assert!(matches!(out_b, WaitOutcome::Ready(false, None)));
}
