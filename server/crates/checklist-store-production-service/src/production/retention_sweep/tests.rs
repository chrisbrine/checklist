use super::super::retention::tests::refused;
use super::state::{ActiveProjectScan, MAX_CACHED_PROJECTS, SweepState};
use checklist_store_operations::maintenance::Sweep;
use checklist_store_records_service::retention_records::{PURGE_LIMIT, PurgeReceiptScan};
use std::ops::ControlFlow;
use std::time::Duration;

fn sample_sweep() -> Sweep {
    Sweep {
        project: Some("p".into()),
        ticket: Some("t0".into()),
        preview: None,
        tickets_complete: true,
    }
}

#[test]
fn lock_timeout_holds_twice_then_passes_on_third_consecutive_failure() {
    let mut state = SweepState::default();
    let mut next = sample_sweep();
    for _ in 0..2 {
        assert!(matches!(
            state.settle_ticket("p", &mut next, "t1".into(), Some(refused("55P03"))),
            ControlFlow::Break(_)
        ));
        assert_eq!(next.ticket.as_deref(), Some("t0"));
    }
    assert!(matches!(
        state.settle_ticket("p", &mut next, "t1".into(), Some(refused("55P03"))),
        ControlFlow::Continue(Some(_))
    ));
    assert_eq!(next.ticket.as_deref(), Some("t1"));
}

#[test]
fn non_lock_error_advances_ticket_and_clears_lock_streak() {
    let mut state = SweepState::default();
    let mut next = sample_sweep();
    assert!(matches!(
        state.settle_ticket("p", &mut next, "t1".into(), Some(refused("55P03"))),
        ControlFlow::Break(_)
    ));
    assert!(matches!(
        state.settle_ticket("p", &mut next, "t1".into(), Some(refused("40001"))),
        ControlFlow::Continue(Some(_))
    ));
    assert_eq!(next.ticket.as_deref(), Some("t1"));
}

#[test]
fn cache_evicts_oldest_project_past_cap() {
    let mut state = SweepState::default();
    for idx in 0..=MAX_CACHED_PROJECTS {
        let project = format!("p{idx}");
        state.insert_scan(ActiveProjectScan {
            project: project.clone(),
            receipts: PurgeReceiptScan::new(project, Vec::new(), PURGE_LIMIT),
            previews: None,
            needs_catch_up: false,
        });
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(state.scans.len(), MAX_CACHED_PROJECTS);
    assert!(!state.scans.contains_key("p0"));
}
