use super::{
    advertise, allows_request,
    dwell::{
        CreditKey, DwellTracker, MIN_DWELL, MotionKind, ProposalOutcome, StillProposal,
        VisibilityState, WindowVisibility,
    },
};
use crate::{capabilities, events};
use checklist_client_transport::sse::Frame;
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
    WindowVisibility::from_flags(true, true, false, false)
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
fn media_capabilities_advertise_and_gate_requests_by_write_scope() {
    let mut caps = crate::ipc::capabilities();
    assert!(!allows_request(&caps, "media_intake_files"));
    assert!(!allows_request(&caps, "media_still"));

    caps.capabilities.clear();
    caps.requests.clear();
    advertise(&mut caps, false, false);
    assert!(caps.capabilities.is_empty() && caps.requests.is_empty());

    advertise(&mut caps, true, true);
    assert_eq!(caps.capabilities, ["media_intake_files", "media_still"]);
    assert_eq!(caps.requests, ["media_intake_files", "media_still"]);
    assert!(allows_request(&caps, "media_intake_files"));
    assert!(allows_request(&caps, "media_still"));

    // Read-only or missing-request windows fail closed even if manually populated.
    caps.actions.clear();
    assert!(!allows_request(&caps, "media_intake_files"));
    assert!(allows_request(&caps, "media_still"));
    caps.requests.clear();
    assert!(!allows_request(&caps, "media_still"));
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
fn img_download_bytes_never_bypass_item_revision_verification() {
    let mut tracker = DwellTracker::default();
    let view = Uuid::new_v4();
    let forged = credit_key(999, "t-1", 1, 'a');
    let real = credit_key(2, "t-1", 1, 'a');
    let t0 = Instant::now();
    tracker.set_window_visibility(view, visible(), t0);

    // Normal <img> load populates verified_bytes without verifying item.revision.
    tracker.record_verified_original(forged.original(), MotionKind::Still);
    let prop = StillProposal::parse(&proposal_json(&forged, "shown"), &media_scope()).unwrap();
    assert_eq!(
        tracker.propose_still(view, prop, t0),
        ProposalOutcome::NeedsVerification {
            key: forged.clone(),
            cached_motion: Some(MotionKind::Still),
        }
    );
    assert!(tracker.tick(t0 + Duration::from_secs(5)).is_empty());
    assert!(!tracker.is_credited(&forged));
    assert_eq!(
        tracker.complete_verification(view, forged.clone(), None, t0 + Duration::from_secs(1)),
        None
    );
    assert!(!tracker.is_credited(&forged));

    // Confirming the true revision activates dwell without re-downloading bytes.
    let t1 = t0 + Duration::from_secs(2);
    let real_prop = StillProposal::parse(&proposal_json(&real, "shown"), &media_scope()).unwrap();
    assert_eq!(
        tracker.propose_still(view, real_prop, t1),
        ProposalOutcome::NeedsVerification {
            key: real.clone(),
            cached_motion: Some(MotionKind::Still),
        }
    );
    assert_eq!(
        tracker.complete_verification(view, real.clone(), Some(MotionKind::Still), t1),
        Some(MIN_DWELL)
    );
    assert!(tracker.tick(t1 + Duration::from_millis(999)).is_empty());
    assert_eq!(tracker.tick(t1 + MIN_DWELL), vec![real.clone()]);
    assert!(tracker.is_credited(&real));

    // Opening a decision dialog sends "away" after >= 1.0s; earned credit stands.
    let away = StillProposal::parse(&proposal_json(&real, "away"), &media_scope()).unwrap();
    assert_eq!(
        tracker.propose_still(view, away, t1 + Duration::from_millis(1200)),
        ProposalOutcome::Away { credited: true }
    );
    assert!(tracker.is_credited(&real));
}

#[test]
fn reduce_motion_never_blocks_still_dwell_but_gates_moving_loop() {
    let mut tracker = DwellTracker::default();
    tracker.set_reduce_motion(true);
    let view = Uuid::new_v4();
    let t0 = Instant::now();
    tracker.set_window_visibility(view, visible(), t0);

    let still = credit_key(1, "t-still", 1, 'b');
    tracker.record_verified_original(still.original(), MotionKind::Still);
    tracker.record_verified_target(still.clone());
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

    let clip = credit_key(1, "t-clip", 1, 'c');
    let paused = MotionKind::MovingLoop {
        loop_duration: Duration::from_secs(2),
        playing: true,
        explicit_play: false,
    };
    tracker.record_verified_original(clip.original(), paused);
    tracker.record_verified_target(clip.clone());
    assert_eq!(
        tracker.propose(view, clip.clone(), VisibilityState::Shown, paused, t0),
        ProposalOutcome::WaitingForVisibility { credited: false }
    );
    assert!(tracker.tick(t0 + Duration::from_secs(5)).is_empty());
    assert!(!tracker.is_credited(&clip));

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
fn visibility_zero_size_occlusion_and_lock_resume_schedule_dwell_timers() {
    let mut tracker = DwellTracker::default();
    let view = Uuid::new_v4();
    let key = credit_key(1, "t-1", 1, 'd');
    let t0 = Instant::now();
    // Zero-size window refuses dwell even when visible/focused; restoring size schedules timer.
    tracker.set_window_visibility(
        view,
        WindowVisibility::from_flags(true, true, false, true),
        t0,
    );
    tracker.record_verified_original(key.original(), MotionKind::Still);
    tracker.record_verified_target(key.clone());
    let shown = StillProposal::parse(&proposal_json(&key, "shown"), &media_scope()).unwrap();
    assert_eq!(
        tracker.propose_still(view, shown, t0),
        ProposalOutcome::WaitingForVisibility { credited: false }
    );
    assert_eq!(
        tracker.set_window_visibility(view, visible(), t0 + Duration::from_millis(100)),
        vec![MIN_DWELL]
    );

    // 600ms + blur + regain focus + 600ms must NOT accumulate to 1.0s credit, and resume schedules.
    let blurred = WindowVisibility::from_flags(true, false, false, false);
    assert!(
        tracker
            .set_window_visibility(view, blurred, t0 + Duration::from_millis(700))
            .is_empty()
    );
    assert_eq!(
        tracker.set_window_visibility(view, visible(), t0 + Duration::from_millis(800)),
        vec![MIN_DWELL]
    );
    assert!(tracker.tick(t0 + Duration::from_millis(1400)).is_empty());

    // Occluded resume stays blocked while locked; unlocking while occluded stays blocked.
    assert!(
        tracker
            .set_host_state(Some(true), Some(true), t0 + Duration::from_secs(5))
            .is_empty()
    );
    assert!(!tracker.is_credited(&key));
    assert!(
        tracker
            .set_host_state(None, Some(false), t0 + Duration::from_secs(6))
            .is_empty()
    );
    assert!(
        tracker
            .set_host_state(None, Some(true), t0 + Duration::from_secs(6))
            .is_empty()
    );
    assert!(
        tracker
            .set_host_state(Some(false), None, t0 + Duration::from_secs(7))
            .is_empty()
    );
    assert_eq!(
        tracker.set_host_state(None, Some(false), t0 + Duration::from_secs(8)),
        vec![(view, MIN_DWELL)]
    );
    assert_eq!(tracker.tick(t0 + Duration::from_secs(9)), vec![key.clone()]);
    assert!(tracker.is_credited(&key));
}

#[test]
fn sse_media_change_and_reset_invalidate_dwell_and_verified_targets() {
    let mut tracker = DwellTracker::default();
    let view = Uuid::new_v4();
    let key = credit_key(1, "t-1", 1, 'e');
    let t0 = Instant::now();
    tracker.set_window_visibility(view, visible(), t0);
    tracker.record_verified_original(key.original(), MotionKind::Still);
    tracker.record_verified_target(key.clone());
    let shown = StillProposal::parse(&proposal_json(&key, "shown"), &media_scope()).unwrap();
    tracker.propose_still(view, shown.clone(), t0);
    assert_eq!(tracker.tick(t0 + MIN_DWELL), vec![key.clone()]);
    assert!(tracker.is_credited(&key));

    // Live SSE media_decision event invalidates credit AND verified_targets (requiring re-verify).
    let mut sse = Frame::default();
    sse.event = "change".into();
    sse.data =
        json!({"project_id": "media-p", "entity_kind": "media_decision", "entity_id": "d-1"})
            .to_string();
    let (project, round_scope) = events::media_change_project(&sse).unwrap();
    assert_eq!((project.as_str(), round_scope.as_str()), ("media-p", "*"));
    tracker.invalidate_scope(&project, &round_scope, None);
    assert!(!tracker.is_credited(&key));
    assert_eq!(
        tracker.propose_still(view, shown, t0 + Duration::from_secs(2)),
        ProposalOutcome::NeedsVerification {
            key: key.clone(),
            cached_motion: Some(MotionKind::Still),
        }
    );

    // SSE reset clears all verified targets and credits; closing last window purges bytes too.
    tracker.record_verified_target(key.clone());
    tracker.invalidate_all();
    assert!(!tracker.is_credited(&key));
    tracker.close_window(view);
}
