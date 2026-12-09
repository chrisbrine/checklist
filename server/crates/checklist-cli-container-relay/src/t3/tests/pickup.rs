use super::{Outcome, Pickup, Registry, Uuid};
use std::time::{Duration, Instant};

// Synthetic note and recipient, captured from POST /mcp on an isolated PostgreSQL fixture.
const ACK: &str = include_str!("pickup/fixtures/ack.json");
const INBOX: &str = include_str!("pickup/fixtures/inbox.json");
const THREAD: &str = "test-thread";

fn check_capture(tool: &str, capture: &str, during_send: bool) {
    let reply = serde_json::from_str(capture).unwrap();
    let key = Pickup {
        session: "23187c18-ace0-4dd9-9a7b-a711dc45db51".parse().unwrap(),
        generation: 1,
        delivery: "d4762635-0341-45cb-b30f-677b3952bb89".parse().unwrap(),
        message: "d1bac984-bedc-4ae4-86e9-a4af4fcba06a".parse().unwrap(),
    };
    let registry = Registry::default();
    let limits = &registry.limits;
    let now = Instant::now();
    let after_cooldown = now + Duration::from_secs(301);
    limits.reserve(THREAD, now, key).unwrap().confirm().unwrap();
    if !during_send {
        limits.finish(THREAD, true);
    }
    registry.observe_pickup(Uuid::new_v4(), key.generation, tool, &reply);
    registry.observe_pickup(key.session, key.generation + 1, tool, &reply);
    assert_eq!(
        limits.reserve(THREAD, after_cooldown, key).err(),
        Some(Outcome::Outstanding)
    );
    registry.observe_pickup(key.session, key.generation, tool, &reply);
    if during_send {
        assert_eq!(
            limits.reserve(THREAD, after_cooldown, key).err(),
            Some(Outcome::Outstanding)
        );
        limits.finish(THREAD, true);
    }
    assert_eq!(
        limits.reserve(THREAD, Instant::now(), key).err(),
        Some(Outcome::Cooldown)
    );
    assert!(limits.reserve(THREAD, after_cooldown, key).is_ok());
}

#[test]
fn captured_inbox_clears_a_wake_before_or_after_send_returns() {
    for during_send in [true, false] {
        check_capture("session_inbox", INBOX, during_send);
    }
}

#[test]
fn captured_ack_clears_a_wake_before_or_after_send_returns() {
    for during_send in [true, false] {
        check_capture("message_ack", ACK, during_send);
    }
}
