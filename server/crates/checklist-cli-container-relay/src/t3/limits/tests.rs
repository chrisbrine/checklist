use super::*;

fn pickup(session: Uuid, generation: i64) -> Pickup {
    Pickup {
        session,
        generation,
        delivery: Uuid::new_v4(),
        message: Uuid::new_v4(),
    }
}
#[test]
fn only_the_matching_pickup_clears_an_outstanding_wake() {
    let lim = Limits::default();
    let (start, later) = (
        Instant::now(),
        Instant::now() + COOLDOWN + Duration::from_secs(1),
    );
    let p = pickup(Uuid::new_v4(), 1);
    lim.reserve("t", start, p).unwrap().confirm().unwrap();
    assert_eq!(lim.reserve("t", later, p).err(), Some(Outcome::Outstanding));
    lim.finish("t", true);
    lim.picked_up(&[Pickup {
        delivery: Uuid::new_v4(),
        ..p
    }]);
    assert_eq!(lim.reserve("t", later, p).err(), Some(Outcome::Outstanding));
    lim.picked_up(&[p]);
    assert_eq!(
        lim.reserve("t", Instant::now(), p).err(),
        Some(Outcome::Cooldown)
    );
    assert!(lim.reserve("t", later, p).is_ok());
}
#[test]
fn a_carried_delivery_clears_the_original_by_message_and_recipient() {
    let lim = Limits::default();
    let (start, later) = (
        Instant::now(),
        Instant::now() + COOLDOWN + Duration::from_secs(1),
    );
    let orig = pickup(Uuid::new_v4(), 2);
    let carried = Pickup {
        generation: 4,
        delivery: Uuid::new_v4(),
        ..orig
    };
    lim.reserve("t", start, orig).unwrap().confirm().unwrap();
    lim.finish("t", true);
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
            ..orig
        },
    ] {
        lim.picked_up(&[other]);
        assert_eq!(
            lim.reserve("t", later, carried).err(),
            Some(Outcome::Outstanding)
        );
    }
    lim.picked_up(&[carried]);
    assert!(lim.reserve("t", later, carried).is_ok());
}
#[test]
fn newer_session_on_same_thread_unblocks_when_old_session_is_not_live_after_cooldown() {
    let lim = Limits::default();
    let start = Instant::now();
    let (soon, later) = (
        start + Duration::from_secs(10),
        start + COOLDOWN + Duration::from_secs(1),
    );
    let (old_sid, new_sid) = (Uuid::new_v4(), Uuid::new_v4());
    let (old, next) = (pickup(old_sid, 1), pickup(new_sid, 1));
    lim.reserve_if_live("t", start, old, |_| false)
        .unwrap()
        .confirm()
        .unwrap();
    lim.finish("t", true);
    assert_eq!(
        lim.reserve_if_live("t", soon, next, |_| false).err(),
        Some(Outcome::Cooldown)
    );
    assert_eq!(
        lim.reserve_if_live("t", later, next, |s| s == old_sid)
            .err(),
        Some(Outcome::Outstanding)
    );
    assert_eq!(
        lim.reserve_if_live("t", later, old, |_| false).err(),
        Some(Outcome::Outstanding)
    );
    assert!(lim.reserve_if_live("t", later, next, |_| false).is_ok());
}
fn fill_outstanding(lim: &Limits, prefix: &str, start: Instant) {
    for i in 0..MAX_TRACKED {
        let t = format!("{prefix}-{i}");
        lim.reserve_if_live(&t, start, pickup(Uuid::new_v4(), 1), |_| true)
            .unwrap()
            .confirm()
            .unwrap();
        lim.finish(&t, true);
    }
}
#[test]
fn prunes_dead_and_expired_outstanding_entries_preventing_capacity_dos_at_4096() {
    let lim = Limits::default();
    fill_outstanding(&lim, "dead", Instant::now());
    let fresh = pickup(Uuid::new_v4(), 1);
    let after = Instant::now() + COOLDOWN + Duration::from_secs(1);
    assert_eq!(
        lim.reserve_if_live("next", after, fresh, |_| true).err(),
        Some(Outcome::StateUnavailable)
    );
    assert!(lim.reserve_if_live("next", after, fresh, |_| false).is_ok());
    let live = Limits::default();
    fill_outstanding(&live, "live", Instant::now());
    let past = Instant::now() + OUTSTANDING_TTL + Duration::from_secs(1);
    assert!(
        live.reserve_if_live("after-ttl", past, fresh, |_| true)
            .is_ok()
    );
}
