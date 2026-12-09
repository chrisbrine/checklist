use super::*;

fn serving(provider_pid: i32) -> Serving {
    Serving {
        shim_pid: provider_pid + 1,
        provider_pid,
        provider_start: 1,
        container_id: "a".repeat(64),
        t3_container: true,
        provider: Provider::Claude,
        generation: 1,
    }
}

#[test]
fn a_session_is_live_only_while_a_registration_holds_it() {
    let registry = Registry::default();
    let session = Uuid::new_v4();
    assert!(registry.serving(session).is_empty());
    let registration = registry.register(session, serving(9));
    assert_eq!(registry.serving(session), [serving(9)]);
    drop(registration);
    assert!(registry.serving(session).is_empty());
    assert!(lock(&registry.live).sessions.is_empty());
}

#[test]
fn two_channels_of_one_session_end_one_at_a_time() {
    let registry = Registry::default();
    let session = Uuid::new_v4();
    let first = registry.register(session, serving(9));
    let second = registry.register(session, serving(19));
    assert_eq!(registry.serving(session), [serving(9), serving(19)]);
    drop(first);
    assert_eq!(registry.serving(session), [serving(19)]);
    drop(second);
    assert!(registry.serving(session).is_empty());
}

#[test]
fn the_same_channel_registered_twice_needs_both_drops() {
    let registry = Registry::default();
    let session = Uuid::new_v4();
    let first = registry.register(session, serving(9));
    let again = registry.register(session, serving(9));
    drop(first);
    assert_eq!(registry.serving(session), [serving(9)]);
    drop(again);
    assert!(registry.serving(session).is_empty());
}

#[test]
fn sessions_and_clones_share_one_registry() {
    let registry = Registry::default();
    let (one, two) = (Uuid::new_v4(), Uuid::new_v4());
    let clone = registry.clone();
    let _one = clone.register(one, serving(9));
    assert_eq!(registry.serving(one), [serving(9)]);
    assert!(registry.serving(two).is_empty());
}

#[test]
fn a_poisoned_lock_keeps_serving_the_map() {
    let registry = Registry::default();
    let session = Uuid::new_v4();
    let _held = registry.register(session, serving(9));
    let poisoner = registry.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poisoner.live.lock();
        panic!("poison the registry lock");
    })
    .join();
    assert!(registry.live.is_poisoned());
    assert_eq!(registry.serving(session), [serving(9)]);
}
