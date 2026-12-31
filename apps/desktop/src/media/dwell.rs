//! Native host visible-dwell media inspection credit state machine (`L337`).
//! Web visibility notifications are treated as proposals only; inspection credit
//! requires host-verified original bytes AND authoritative `media_item_get`
//! target revision confirmation, an active unobscured foreground window on an
//! unlocked session, and an uninterrupted monotonic dwell (`>= 1.0s`).
pub use super::dwell_types::{
    CreditKey, MIN_DWELL, MotionKind, OriginalKey, ProposalOutcome, StillProposal, VisibilityState,
    WindowVisibility,
};
use super::{
    dwell_types::{ActiveDwell, SlotKey},
    dwell_visibility::motion_or_still,
};
use checklist_desktop_core::PageProject;
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_VERIFIED_ORIGINALS: usize = 512;
const MAX_VERIFIED_TARGETS: usize = 512;
const MAX_CREDITED_ITEMS: usize = 1_024;

#[derive(Default)]
pub struct DwellTracker {
    pub(super) verified_bytes: HashMap<OriginalKey, MotionKind>,
    pub(super) verified_targets: HashSet<CreditKey>,
    pub(super) windows: HashMap<Uuid, WindowVisibility>,
    pub(super) session_locked: bool,
    pub(super) app_occluded: bool,
    pub(super) reduce_motion: bool,
    pub(super) active: HashMap<(Uuid, SlotKey), ActiveDwell>,
    pub(super) credited: HashSet<CreditKey>,
}

impl DwellTracker {
    #[cfg(test)]
    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
    }

    pub fn record_verified_original(&mut self, original: OriginalKey, motion: MotionKind) {
        if self.verified_bytes.len() >= MAX_VERIFIED_ORIGINALS {
            self.verified_bytes.clear();
        }
        self.verified_bytes.insert(original, motion);
    }

    pub fn record_verified_target(&mut self, key: CreditKey) {
        if self.verified_targets.len() >= MAX_VERIFIED_TARGETS {
            self.verified_targets.clear();
        }
        self.verified_targets.insert(key);
    }

    pub fn is_credited(&self, key: &CreditKey) -> bool {
        self.credited.contains(key)
    }

    pub fn close_window(&mut self, view: Uuid) {
        self.windows.remove(&view);
        self.active.retain(|(owner, _), _| *owner != view);
        if self.windows.is_empty() {
            self.verified_bytes.clear();
            self.verified_targets.clear();
            self.credited.clear();
        }
    }

    pub fn retain_projects(&mut self, projects: &[PageProject]) {
        let allowed: HashSet<&str> = projects.iter().map(|p| p.id.as_str()).collect();
        self.verified_bytes
            .retain(|k, _| allowed.contains(k.project_id.as_str()));
        self.verified_targets
            .retain(|k| allowed.contains(k.project_id.as_str()));
        self.active
            .retain(|_, entry| allowed.contains(entry.key.project_id.as_str()));
        self.credited
            .retain(|k| allowed.contains(k.project_id.as_str()));
    }

    pub fn invalidate_scope(&mut self, project: &str, round_id: &str, item_id: Option<&str>) {
        let matches = |p: &str, r: &str, i: &str| {
            p == project
                && (round_id == "*" || r == round_id)
                && item_id.is_none_or(|target| target == i)
        };
        self.active
            .retain(|_, e| !matches(&e.key.project_id, &e.key.round_id, &e.key.item_id));
        self.credited
            .retain(|k| !matches(&k.project_id, &k.round_id, &k.item_id));
        self.verified_targets
            .retain(|k| !matches(&k.project_id, &k.round_id, &k.item_id));
    }

    pub fn invalidate_all(&mut self) {
        self.active.clear();
        self.credited.clear();
        self.verified_targets.clear();
    }

    pub fn propose_still(
        &mut self,
        view: Uuid,
        proposal: StillProposal,
        now: Instant,
    ) -> ProposalOutcome {
        let motion = motion_or_still(self.verified_bytes.get(&proposal.key.original()).copied());
        self.propose(view, proposal.key, proposal.state, motion, now)
    }

    pub fn propose(
        &mut self,
        view: Uuid,
        key: CreditKey,
        state: VisibilityState,
        motion: MotionKind,
        now: Instant,
    ) -> ProposalOutcome {
        self.active.retain(|_, e| !e.key.replaced_by(&key));
        self.credited.retain(|existing| !existing.replaced_by(&key));
        self.verified_targets
            .retain(|existing| !existing.replaced_by(&key));
        let slot = (view, key.slot());
        if state == VisibilityState::Away {
            if self.window_inspectable(view) {
                self.promote_slot(&slot, now);
            }
            self.active.remove(&slot);
            return ProposalOutcome::Away {
                credited: self.is_credited(&key),
            };
        }
        let cached_motion = self.verified_bytes.get(&key.original()).copied();
        if !self.verified_targets.contains(&key) || cached_motion.is_none() {
            self.active.insert(
                slot,
                ActiveDwell {
                    key: key.clone(),
                    started_at: None,
                    required: None,
                    motion: cached_motion.unwrap_or(motion),
                },
            );
            return ProposalOutcome::NeedsVerification { key, cached_motion };
        }
        self.activate_verified(view, slot, key, motion, now)
    }

    pub fn complete_verification(
        &mut self,
        view: Uuid,
        key: CreditKey,
        verified_motion: Option<MotionKind>,
        now: Instant,
    ) -> Option<Duration> {
        let slot = (view, key.slot());
        let Some(motion) = verified_motion else {
            self.active.remove(&slot);
            self.verified_targets.remove(&key);
            self.credited.remove(&key);
            return None;
        };
        self.record_verified_original(key.original(), motion);
        self.record_verified_target(key.clone());
        if self.active.get(&slot).is_none_or(|e| e.key != key) {
            return None;
        }
        match self.activate_verified(view, slot, key, motion, now) {
            ProposalOutcome::DwellActive { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<CreditKey> {
        if self.session_locked || self.app_occluded {
            return Vec::new();
        }
        let mut newly_credited = Vec::new();
        let keys: Vec<_> = self.active.keys().cloned().collect();
        for slot in keys {
            if self.window_inspectable(slot.0)
                && let Some(promoted) = self.promote_slot(&slot, now)
            {
                newly_credited.push(promoted);
            }
        }
        newly_credited
    }

    fn activate_verified(
        &mut self,
        view: Uuid,
        slot: (Uuid, SlotKey),
        key: CreditKey,
        motion: MotionKind,
        now: Instant,
    ) -> ProposalOutcome {
        let required = motion.required_dwell(self.effective_reduce_motion());
        let inspectable = self.window_inspectable(view);
        if let Some(existing) = self.active.get(&slot)
            && existing.key == key
            && existing.motion == motion
            && existing.started_at.is_some()
            && inspectable
        {
            let deadline = existing.required.unwrap_or(MIN_DWELL);
            self.promote_slot(&slot, now);
            return ProposalOutcome::DwellActive {
                deadline,
                credited: self.is_credited(&key),
            };
        }
        let started_at = (inspectable && required.is_some()).then_some(now);
        self.active.insert(
            slot,
            ActiveDwell {
                key: key.clone(),
                started_at,
                required,
                motion,
            },
        );
        match (started_at, required) {
            (Some(_), Some(deadline)) => ProposalOutcome::DwellActive {
                deadline,
                credited: self.is_credited(&key),
            },
            _ => ProposalOutcome::WaitingForVisibility {
                credited: self.is_credited(&key),
            },
        }
    }

    pub(super) fn promote_slot(
        &mut self,
        slot: &(Uuid, SlotKey),
        now: Instant,
    ) -> Option<CreditKey> {
        let entry = self.active.get(slot)?;
        if now.saturating_duration_since(entry.started_at?) < entry.required? {
            return None;
        }
        let key = entry.key.clone();
        if self.credited.len() >= MAX_CREDITED_ITEMS {
            self.credited.clear();
        }
        self.credited.insert(key.clone()).then_some(key)
    }
}
