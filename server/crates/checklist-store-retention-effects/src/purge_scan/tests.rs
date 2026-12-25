use super::*;

#[test]
fn timeout_backoff_shrinks_units_before_abandoning() {
    let target = TicketTarget {
        task_id: "t1".into(),
        keys: vec!["t1".into()],
    };
    let mut scan = PurgeReceiptScan::new("p".into(), vec![target], 10);
    assert_eq!(scan.page_limit, DEFAULT_PAGE_LIMIT);
    assert!(!scan.note_timeout(false));
    assert_eq!(scan.page_limit, 250);
    assert!(!scan.note_timeout(false));
    assert_eq!(scan.page_limit, 62);
    assert!(!scan.note_timeout(false));
    assert_eq!(scan.page_limit, 15);
    assert!(!scan.note_timeout(false));
    assert_eq!(scan.page_limit, MIN_PAGE_LIMIT);
    assert!(!scan.note_timeout(true));
    assert!(!scan.note_timeout(false));
    assert!(scan.note_timeout(false));
}

#[test]
fn exact_overflow_counts_shared_and_ticket_matches_without_double_counting() {
    let target = TicketTarget {
        task_id: "t1".into(),
        keys: vec!["k1".into()],
    };
    let mut scan = PurgeReceiptScan::new("p".into(), vec![target], 2);
    let k1 = ("u".into(), "1".into());
    let k2 = ("u".into(), "2".into());
    let k3 = ("u".into(), "3".into());
    scan.insert_shared(k1.clone(), false);
    scan.insert_key_matches(&k1, false, &["k1".into()]);
    scan.insert_key_matches(&k2, false, &["k1".into()]);
    assert!(!scan.tickets[0].overflowed);
    scan.insert_key_matches(&k3, false, &["k1".into()]);
    assert!(scan.tickets[0].overflowed);
}
