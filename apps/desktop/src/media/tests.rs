use super::{
    advertise,
    dwell::{
        CreditKey, DwellTracker, MIN_DWELL, MotionKind, ProposalOutcome, StillProposal,
        VisibilityState, WindowVisibility,
    },
};
use crate::capabilities;
use checklist_desktop_core as core;
use serde_json::json;
use std::time::{Duration, Instant};
use uuid::Uuid;

fn media_scope() -> core::DesktopScope {
    let project = core::PageProject::new("media-p", "Media Project", false).unwrap();
    let kind = core::SurfaceKind::Workspace {
        surface: "workspace".into(),
    };
    core::DesktopScope::new(kind, vec![project]).unwrap()
}

fn visible() -> WindowVisibility {
    WindowVisibility {
        visible: true,
        focused: true,
        occluded: false,
        minimized: false,
    }
}

fn credit_key(revision: i64, target: &str, version: i64, sha: char) -> CreditKey {
    CreditKey {
        project_id: "media-p".into(),
        round_id: "r-1".into(),
        item_id: "i-1".into(),
        target_id: target.into(),
        revision,
        reference_id: "ref-1".into(),
        version,
        sha256: sha.to_string().repeat(64),
    }
}

fn proposal_json(key: &CreditKey, state: &str) -> String {
    json!({
        "project_id": key.project_id,
        "round_id": key.round_id,
        "item_id": key.item_id,
        "target_id": key.target_id,
        "revision": key.revision.to_string(),
        "reference_id": key.reference_id,
        "version": key.version.to_string(),
        "sha256": key.sha256,
        "state": state,
    })
    .to_string()
}

#[test]
fn media_capabilities_advertise_only_when_supported_and_writable() {
    let mut caps = crate::ipc::capabilities();
    caps.capabilities.clear();
    caps.requests.clear();
    advertise(&mut caps, false, false);
    assert!(caps.capabilities.is_empty() && caps.requests.is_empty());

    advertise(&mut caps, true, true);
    assert_eq!(caps.capabilities, ["media_intake_files", "media_still"]);
    assert_eq!(caps.requests, ["media_intake_files", "media_still"]);

    caps.capabilities.clear();
    caps.requests.clear();
    caps.actions.clear();
    advertise(&mut caps, true, true);
    assert_eq!(caps.capabilities, ["media_still"]);
    assert_eq!(caps.requests, ["media_still"]);
}

#[test]
fn direct_envelopes_translate_media_ops_and_reject_spoofing() {
    let view = Uuid::new_v4();
    let intake = json!({
        "operation": "media_intake_files", "view": view, "version": "1", "number": "10",
        "project_id": "media-p", "round_id": "r-1", "task_id": ""
    })
    .to_string();
    let encoded = capabilities::envelope(&intake).unwrap();
    let req = core::BridgeRequest::parse(&encoded, view, 9).unwrap();
    assert_eq!(req.operation, core::BridgeOperation::Place);
    assert!(req.field("place").starts_with("native:media_intake_files:"));
    assert!(capabilities::prepare(req.field("place"), &media_scope(), &mut None, false).is_err());

    let key = credit_key(1, "t-1", 1, 'a');
    let still = json!({
        "operation": "media_still", "view": view, "version": "1", "number": "11",
        "project_id": key.project_id, "round_id": key.round_id, "item_id": key.item_id,
        "target_id": key.target_id, "revision": "1", "reference_id": key.reference_id,
        "version": "1", "sha256": key.sha256, "state": "shown"
    })
    .to_string();
    let encoded_still = capabilities::envelope(&still).unwrap();
    let still_req = core::BridgeRequest::parse(&encoded_still, view, 10).unwrap();
    assert!(still_req.field("place").starts_with("native:media_still:"));
    assert!(StillProposal::parse(&proposal_json(&key, "shown"), &media_scope()).is_ok());

    for bad in [
        r#"{"project_id":"foreign","round_id":"r","item_id":"i","target_id":"t","revision":"1","reference_id":"f","version":"1","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","state":"shown"}"#,
        r#"{"project_id":"media-p","round_id":"r","item_id":"i","target_id":"t","revision":"0","reference_id":"f","version":"1","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","state":"shown"}"#,
        r#"{"project_id":"media-p","round_id":"r","item_id":"i","target_id":"t","revision":"1","reference_id":"f","version":"1","sha256":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","state":"shown"}"#,
        r#"{"project_id":"media-p","round_id":"r","item_id":"i","target_id":"t","revision":"1","reference_id":"f","version":"1","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","state":"hidden"}"#,
    ] {
        assert!(StillProposal::parse(bad, &media_scope()).is_err());
    }
}

#[test]
fn still_dwell_requires_verified_bytes_visible_window_and_uninterrupted_second() {
    let mut tracker = DwellTracker::default();
    let view = Uuid::new_v4();
    let key = credit_key(1, "t-1", 1, 'a');
    let t0 = Instant::now();
    tracker.set_window_visibility(view, visible(), t0);

    // Unverified bytes never start a dwell or grant credit.
    let prop = StillProposal::parse(&proposal_json(&key, "shown"), &media_scope()).unwrap();
    assert_eq!(
        tracker.propose_still(view, prop.clone(), t0),
        ProposalOutcome::NeedsVerification(key.clone())
    );
    assert!(tracker.tick(t0 + Duration::from_secs(2)).is_empty());
    assert!(!tracker.is_credited(&key));

    // Host verification completes; dwell starts fresh at verification time.
    let t1 = t0 + Duration::from_secs(2);
    assert_eq!(
        tracker.complete_verification(view, key.clone(), Some(MotionKind::Still), t1),
        Some(MIN_DWELL)
    );
    assert!(tracker.tick(t1 + Duration::from_millis(999)).is_empty());
    assert!(!tracker.is_credited(&key));
    assert_eq!(tracker.tick(t1 + MIN_DWELL), vec![key.clone()]);
    assert!(tracker.is_credited(&key));

    // Opening a decision dialog sends "away" after >= 1.0s; earned credit stands.
    let away = StillProposal::parse(&proposal_json(&key, "away"), &media_scope()).unwrap();
    assert_eq!(
        tracker.propose_still(view, away, t1 + Duration::from_millis(1200)),
        ProposalOutcome::Away { credited: true }
    );
    assert!(tracker.is_credited(&key));
}

#[test]
fn reduce_motion_never_blocks_still_dwell_but_gates_moving_loop() {
    let mut tracker = DwellTracker::default();
    tracker.set_reduce_motion(true);
    let view = Uuid::new_v4();
    let t0 = Instant::now();
    tracker.set_window_visibility(view, visible(), t0);

    // Still image still earns credit after 1.0s with Reduce Motion enabled.
    let still = credit_key(1, "t-still", 1, 'b');
    tracker.record_verified_original(still.original(), MotionKind::Still);
    let prop = StillProposal::parse(&proposal_json(&still, "shown"), &media_scope()).unwrap();
    assert_eq!(
        tracker.propose_still(view, prop, t0),
        ProposalOutcome::DwellActive {
            deadline: MIN_DWELL,
            credited: false,
        }
    );
    assert_eq!(tracker.tick(t0 + MIN_DWELL), vec![still.clone()]);
    assert!(tracker.is_credited(&still));

    // Moving loop under Reduce Motion earns no credit unless explicitly played.
    let clip = credit_key(1, "t-clip", 1, 'c');
    let paused = MotionKind::MovingLoop {
        loop_duration: Duration::from_secs(2),
        playing: true,
        explicit_play: false,
    };
    tracker.record_verified_original(clip.original(), paused);
    assert_eq!(
        tracker.propose(view, clip.clone(), VisibilityState::Shown, paused, t0),
        ProposalOutcome::WaitingForVisibility { credited: false }
    );
    assert!(tracker.tick(t0 + Duration::from_secs(5)).is_empty());
    assert!(!tracker.is_credited(&clip));

    // Explicit Play grants credit after one full uninterrupted visible loop (2.0s).
    let explicit = MotionKind::MovingLoop {
        loop_duration: Duration::from_secs(2),
        playing: true,
        explicit_play: true,
    };
    assert_eq!(
        tracker.propose(view, clip.clone(), VisibilityState::Shown, explicit, t0),
        ProposalOutcome::DwellActive {
            deadline: Duration::from_secs(2),
            credited: false,
        }
    );
    assert!(tracker.tick(t0 + Duration::from_millis(1900)).is_empty());
    assert_eq!(
        tracker.tick(t0 + Duration::from_secs(2)),
        vec![clip.clone()]
    );
    assert!(tracker.is_credited(&clip));
}

#[test]
fn interruptions_lock_and_replacements_reset_dwell_and_invalidate_credit() {
    let mut tracker = DwellTracker::default();
    let view = Uuid::new_v4();
    let key = credit_key(1, "t-1", 1, 'd');
    let t0 = Instant::now();
    tracker.set_window_visibility(view, visible(), t0);
    tracker.record_verified_original(key.original(), MotionKind::Still);
    let shown = StillProposal::parse(&proposal_json(&key, "shown"), &media_scope()).unwrap();

    // 600ms + blur + regain focus + 600ms must NOT accumulate to 1.0s credit.
    tracker.propose_still(view, shown, t0);
    let blurred = WindowVisibility {
        focused: false,
        ..visible()
    };
    tracker.set_window_visibility(view, blurred, t0 + Duration::from_millis(600));
    tracker.set_window_visibility(view, visible(), t0 + Duration::from_millis(700));
    assert!(tracker.tick(t0 + Duration::from_millis(1300)).is_empty());
    assert!(!tracker.is_credited(&key));

    // App occlusion interrupts before 1.0s; session lock never promotes even past 1.0s.
    tracker.set_host_state(None, Some(true), t0 + Duration::from_millis(1400));
    tracker.set_host_state(None, Some(false), t0 + Duration::from_millis(1500));
    tracker.set_host_state(Some(true), None, t0 + Duration::from_secs(5));
    assert!(!tracker.is_credited(&key));
    tracker.set_host_state(Some(false), None, t0 + Duration::from_secs(6));
    assert_eq!(tracker.tick(t0 + Duration::from_secs(7)), vec![key.clone()]);
    assert!(tracker.is_credited(&key));

    // Target/revision replacement immediately invalidates old credit.
    let next = credit_key(2, "t-2", 2, 'e');
    let next_prop = StillProposal::parse(&proposal_json(&next, "shown"), &media_scope()).unwrap();
    tracker.propose_still(view, next_prop, t0 + Duration::from_secs(8));
    assert!(!tracker.is_credited(&key));

    // Closing last window purges verified copies and credits.
    tracker.record_verified_original(next.original(), MotionKind::Still);
    tracker.close_window(view);
    assert!(!tracker.is_credited(&next));
}
