use super::*;

#[test]
fn only_the_matching_pickup_clears_an_outstanding_wake() {
    let limits = Limits::default();
    let start = Instant::now();
    let later = start + COOLDOWN + Duration::from_secs(1);
    let pickup = Pickup {
        session: Uuid::new_v4(),
        generation: 1,
        delivery: Uuid::new_v4(),
        message: Uuid::new_v4(),
    };
    limits
        .reserve("thread", start, pickup)
        .unwrap()
        .confirm()
        .unwrap();
    assert_eq!(
        limits.reserve("thread", later, pickup).err(),
        Some(Outcome::Outstanding)
    );
    limits.finish("thread", true);
    let other = Pickup {
        delivery: Uuid::new_v4(),
        ..pickup
    };
    limits.picked_up(&[other]);
    assert_eq!(
        limits.reserve("thread", later, pickup).err(),
        Some(Outcome::Outstanding)
    );
    limits.picked_up(&[pickup]);
    assert_eq!(
        limits.reserve("thread", Instant::now(), pickup).err(),
        Some(Outcome::Cooldown)
    );
    assert!(limits.reserve("thread", later, pickup).is_ok());
}

#[test]
fn a_carried_delivery_clears_the_original_by_message_and_recipient() {
    let limits = Limits::default();
    let start = Instant::now();
    let later = start + COOLDOWN + Duration::from_secs(1);
    let original = Pickup {
        session: Uuid::new_v4(),
        generation: 2,
        delivery: Uuid::new_v4(),
        message: Uuid::new_v4(),
    };
    let carried = Pickup {
        generation: 4,
        delivery: Uuid::new_v4(),
        ..original
    };
    limits
        .reserve("thread", start, original)
        .unwrap()
        .confirm()
        .unwrap();
    limits.finish("thread", true);
    for other in [
        Pickup {
            session: Uuid::new_v4(),
            ..carried
        },
        Pickup {
            message: Uuid::new_v4(),
            ..carried
        },
        Pickup {
            generation: 1,
            ..original
        },
    ] {
        limits.picked_up(&[other]);
        assert_eq!(
            limits.reserve("thread", later, carried).err(),
            Some(Outcome::Outstanding)
        );
    }
    limits.picked_up(&[carried]);
    assert!(limits.reserve("thread", later, carried).is_ok());
}

#[test]
fn newer_session_on_same_thread_unblocks_when_old_session_is_not_live_after_cooldown() {
    let limits = Limits::default();
    let start = Instant::now();
    let (soon, later) = (
        start + Duration::from_secs(10),
        start + COOLDOWN + Duration::from_secs(1),
    );
    let (old_sid, new_sid) = (Uuid::new_v4(), Uuid::new_v4());
    let old = Pickup {
        session: old_sid,
        generation: 1,
        delivery: Uuid::new_v4(),
        message: Uuid::new_v4(),
    };
    let next = Pickup {
        session: new_sid,
        generation: 1,
        delivery: Uuid::new_v4(),
        message: Uuid::new_v4(),
    };
    limits
        .reserve_if_live("t", start, old, |_| false)
        .unwrap()
        .confirm()
        .unwrap();
    limits.finish("t", true);
    assert_eq!(
        limits.reserve_if_live("t", soon, next, |_| false).err(),
        Some(Outcome::Cooldown)
    );
    assert_eq!(
        limits
            .reserve_if_live("t", later, next, |s| s == old_sid)
            .err(),
        Some(Outcome::Outstanding)
    );
    assert_eq!(
        limits.reserve_if_live("t", later, old, |_| false).err(),
        Some(Outcome::Outstanding)
    );
    assert!(limits.reserve_if_live("t", later, next, |_| false).is_ok());
}
