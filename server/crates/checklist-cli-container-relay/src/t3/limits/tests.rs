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
