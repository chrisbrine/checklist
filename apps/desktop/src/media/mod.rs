//! Native media coordination for Finder intake metadata (`L349`), verified
//! visible-dwell inspection credit (`L337`), and cross-window round desk
//! settlement (`L347`).
pub mod desk;
mod desk_receipt;
mod desk_types;
pub mod dwell;
mod dwell_types;
mod dwell_visibility;
pub mod intake;
mod intake_files;
mod reconcile;
pub mod verify;

use crate::{auth::Session, ipc::Signal, journal::Intent, window::Proxy};
use anyhow::Result;
use checklist_desktop_core::{BridgeCapabilities, PageProject, TransportReply};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Scoped cross-window notification telling open windows to recheck authoritative
/// pending media command receipts without settling anything from the event itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MediaNotice {
    pub project: String,
    pub round_id: String,
    pub source: Option<Uuid>,
}

/// Advertise native media capabilities only when their host handlers are active.
pub fn advertise(caps: &mut BridgeCapabilities, intake_available: bool, still_available: bool) {
    let allow_intake = intake_available && caps.allows_action("*");
    let mut add = |name: &str| {
        if !caps.capabilities.iter().any(|existing| existing == name) {
            caps.capabilities.push(name.into());
        }
        if !caps.requests.iter().any(|existing| existing == name) {
            caps.requests.push(name.into());
        }
    };
    if allow_intake {
        add("media_intake_files");
    }
    if still_available {
        add("media_still");
    }
}

pub fn is_native_operation(name: &str) -> bool {
    matches!(name, "media_intake_files" | "media_still")
}

/// Verify that a window's advertised capabilities and write scope permit a native media op.
pub fn allows_request(caps: &BridgeCapabilities, op: &str) -> bool {
    let advertised =
        caps.requests.iter().any(|r| r == op) && caps.capabilities.iter().any(|c| c == op);
    match op {
        "media_intake_files" => advertised && caps.allows_action("*"),
        "media_still" => advertised,
        _ => false,
    }
}

#[derive(Default)]
struct SharedMedia {
    dwell: dwell::DwellTracker,
    desk: desk::RoundDesk,
}

/// Process-wide media state shared across all open desktop workspace windows.
#[derive(Clone, Default)]
pub struct MediaHub(Arc<Mutex<SharedMedia>>);

impl MediaHub {
    fn lock_dwell(&self) -> (std::sync::MutexGuard<'_, SharedMedia>, Instant, bool) {
        let locked = crate::platform::lifecycle::locked();
        let mut inner = self.0.lock().expect("media state");
        let now = Instant::now();
        if locked {
            let _ = inner.dwell.set_host_state(Some(true), None, now);
        }
        (inner, now, locked)
    }

    pub fn set_window_visibility(
        &self,
        view: Uuid,
        visibility: dwell::WindowVisibility,
    ) -> Vec<Duration> {
        let (mut inner, now, _) = self.lock_dwell();
        inner.dwell.set_window_visibility(view, visibility, now)
    }

    pub fn set_host_state(
        &self,
        locked: Option<bool>,
        occluded: Option<bool>,
    ) -> Vec<(Uuid, Duration)> {
        let mut inner = self.0.lock().expect("media state");
        inner.dwell.set_host_state(locked, occluded, Instant::now())
    }

    pub fn close_window(&self, view: Uuid) {
        let mut inner = self.0.lock().expect("media state");
        inner.dwell.close_window(view);
    }

    pub fn retain_projects(&self, projects: &[PageProject]) {
        let mut inner = self.0.lock().expect("media state");
        inner.dwell.retain_projects(projects);
        inner.desk.retain_projects(projects);
    }

    pub fn record_verified_original(&self, original: dwell::OriginalKey, mime: &str) {
        let mut inner = self.0.lock().expect("media state");
        inner
            .dwell
            .record_verified_original(original, verify::motion_for_mime(mime));
    }

    pub fn propose_still(
        &self,
        view: Uuid,
        proposal: dwell::StillProposal,
    ) -> dwell::ProposalOutcome {
        let (mut inner, now, _) = self.lock_dwell();
        inner.dwell.propose_still(view, proposal, now)
    }

    pub fn complete_verification(
        &self,
        view: Uuid,
        key: dwell::CreditKey,
        verified_motion: Option<dwell::MotionKind>,
    ) -> Option<Duration> {
        let (mut inner, now, _) = self.lock_dwell();
        inner
            .dwell
            .complete_verification(view, key, verified_motion, now)
    }

    pub fn tick_dwells(&self) -> Vec<dwell::CreditKey> {
        let (mut inner, now, locked) = self.lock_dwell();
        if locked {
            return Vec::new();
        }
        inner.dwell.tick(now)
    }

    pub fn invalidate_round_item(&self, project: &str, round_id: &str, item_id: Option<&str>) {
        let mut inner = self.0.lock().expect("media state");
        inner.dwell.invalidate_scope(project, round_id, item_id);
    }

    pub fn invalidate_all_dwells(&self) {
        let mut inner = self.0.lock().expect("media state");
        inner.dwell.invalidate_all();
    }

    #[cfg(test)]
    pub(crate) fn desk_pending_count(&self) -> usize {
        self.0.lock().expect("media state").desk.pending_count()
    }

    pub async fn read_and_observe(
        &self,
        view: Uuid,
        proxy: &Proxy,
        session: &Session,
        path: &str,
        validator: &str,
    ) -> Result<TransportReply> {
        let (reply, notice) = self
            .read_and_observe_raw(view, session, path, validator)
            .await?;
        if let Some(notice) = notice {
            let _ = proxy.send_event(Signal::MediaBroadcast(notice));
        }
        Ok(reply)
    }

    pub(super) async fn read_and_observe_raw(
        &self,
        view: Uuid,
        session: &Session,
        path: &str,
        validator: &str,
    ) -> Result<(TransportReply, Option<MediaNotice>)> {
        let resource = path.split('?').next().unwrap_or_default();
        let target = if checklist_wire::browser_write::is_owner_read_path(resource) {
            crate::runtime::native_path(path)?
        } else {
            format!("/v1/owner/web{path}")
        };
        let mapping = reconcile::prepare_command_read(&session.state, &target)?;
        let upstream = mapping
            .as_ref()
            .map_or(target.as_str(), |m| m.upstream_path.as_str());
        let mut reply = session.transport.read(upstream, Some(validator)).await?;
        if let Some(map) = &mapping {
            reconcile::rewrite_command_reply(session, map, &mut reply)?;
        }
        let notice = self.0.lock().expect("media state").desk.observe_read(
            view,
            &target,
            reply.status,
            reply.body.as_deref(),
        );
        if let Some(notice) = &notice {
            self.invalidate_round_item(&notice.project, &notice.round_id, None);
        }
        Ok((reply, notice))
    }

    /// Guard cross-window single/group media decisions against conflicting double
    /// submits, execute the signed owner command, settle or retain pending locks,
    /// and broadcast `checklistChange` on authoritative transitions.
    pub async fn execute_command(
        &self,
        view: Uuid,
        proxy: &Proxy,
        session: &Session,
        intent: Intent,
        command_id: Uuid,
    ) -> Result<TransportReply> {
        let (result, notice) = self
            .execute_command_raw(view, session, intent, command_id)
            .await;
        if let Some(notice) = notice {
            let _ = proxy.send_event(Signal::MediaBroadcast(notice));
        }
        result
    }

    pub(super) async fn execute_command_raw(
        &self,
        view: Uuid,
        session: &Session,
        intent: Intent,
        command_id: Uuid,
    ) -> (Result<TransportReply>, Option<MediaNotice>) {
        let method = match intent.method() {
            Ok(m) => m.to_owned(),
            Err(error) => return (Err(error), None),
        };
        let project = intent.project.clone();
        let round = intent.args["round_id"].as_str().unwrap_or("*").to_owned();
        let tracked = desk::is_media_decision_command(&method);
        if tracked {
            let acquired = self.0.lock().expect("media state").desk.acquire_command(
                view,
                project.as_deref(),
                &method,
                command_id,
                &intent.args,
            );
            if let Err(conflict) = acquired {
                return (Ok(conflict), None);
            }
        }
        let result = crate::runtime::write(session, intent, command_id).await;
        let notice = if tracked {
            self.0
                .lock()
                .expect("media state")
                .desk
                .finish_command(command_id, result.as_ref().ok())
        } else {
            broadcast_if_applied(&method, project.as_deref(), &round, view, &result)
        };
        if let Some(notice) = &notice {
            self.invalidate_round_item(&notice.project, &notice.round_id, None);
        }
        (result, notice)
    }
}

fn broadcast_if_applied(
    method: &str,
    project: Option<&str>,
    round: &str,
    view: Uuid,
    result: &Result<TransportReply>,
) -> Option<MediaNotice> {
    if !desk::is_media_broadcast_command(method) {
        return None;
    }
    let project = project?;
    let reply = result.as_ref().ok()?;
    if reply.status >= 300 {
        return None;
    }
    let body: Value = serde_json::from_str(reply.body.as_deref()?).ok()?;
    if body["status"] != json!("succeeded") {
        return None;
    }
    Some(MediaNotice {
        project: project.to_owned(),
        round_id: round.to_owned(),
        source: Some(view),
    })
}

#[cfg(test)]
mod desk_tests;
#[cfg(test)]
mod intake_fixture;
#[cfg(test)]
mod intake_tests;
#[cfg(test)]
mod intake_tls;
#[cfg(test)]
mod reconcile_tests;
#[cfg(test)]
mod tests;
