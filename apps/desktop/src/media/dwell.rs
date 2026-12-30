//! Native host visible-dwell media inspection credit state machine (`L337`).
//! Web visibility notifications are treated as proposals only; inspection credit
//! requires host-verified original bytes, an active unobscured foreground window
//! on an unlocked session, and an uninterrupted monotonic dwell (`>= 1.0s`).
use super::dwell_types::{ActiveDwell, SlotKey};
pub use super::dwell_types::{
    CreditKey, MIN_DWELL, MotionKind, OriginalKey, ProposalOutcome, StillProposal, VisibilityState,
    WindowVisibility,
};
use checklist_desktop_core::PageProject;
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_VERIFIED_ORIGINALS: usize = 512;
const MAX_CREDITED_ITEMS: usize = 1_024;

#[derive(Default)]
pub struct DwellTracker {
    verified: HashMap<OriginalKey, MotionKind>,
    windows: HashMap<Uuid, WindowVisibility>,
    session_locked: bool,
    app_occluded: bool,
    reduce_motion: bool,
    active: HashMap<(Uuid, SlotKey), ActiveDwell>,
    credited: HashSet<CreditKey>,
}

impl DwellTracker {
    #[cfg(test)]
    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
    }

    pub fn record_verified_original(&mut self, original: OriginalKey, motion: MotionKind) {
        if self.verified.len() >= MAX_VERIFIED_ORIGINALS {
            self.verified.clear();
        }
        self.verified.insert(original, motion);
    }

    pub fn is_credited(&self, key: &CreditKey) -> bool {
        self.credited.contains(key)
    }

    pub fn set_window_visibility(
        &mut self,
        view: Uuid,
        visibility: WindowVisibility,
        now: Instant,
    ) {
        let was_ok = self.window_inspectable(view);
        self.windows.insert(view, visibility);
        let is_ok = self.window_inspectable(view);
        if was_ok && !is_ok {
            self.interrupt_window(view, now);
        } else if !was_ok && is_ok {
            self.start_waiting_on_window(view, now);
        }
    }

    /// Update host session lock or app occlusion state. Lock never promotes dwell.
    pub fn set_host_state(&mut self, locked: Option<bool>, occluded: Option<bool>, now: Instant) {
        if let Some(locked) = locked {
            self.session_locked = locked;
            if locked {
                for entry in self.active.values_mut() {
                    entry.started_at = None;
                }
            } else {
                self.start_all_waiting(now);
            }
        }
        if let Some(occluded) = occluded
            && self.app_occluded != occluded
        {
            self.app_occluded = occluded;
            let views: Vec<_> = self.windows.keys().copied().collect();
            for view in views {
                if occluded {
                    self.interrupt_window(view, now);
                } else {
                    self.start_waiting_on_window(view, now);
                }
            }
        }
    }

    pub fn close_window(&mut self, view: Uuid) {
        self.windows.remove(&view);
        self.active.retain(|(owner, _), _| *owner != view);
        if self.windows.is_empty() {
            self.verified.clear();
            self.credited.clear();
        }
    }

    pub fn retain_projects(&mut self, projects: &[PageProject]) {
        let allowed: HashSet<&str> = projects.iter().map(|p| p.id.as_str()).collect();
        self.verified
            .retain(|k, _| allowed.contains(k.project_id.as_str()));
        self.active
            .retain(|_, entry| allowed.contains(entry.key.project_id.as_str()));
        self.credited
            .retain(|k| allowed.contains(k.project_id.as_str()));
    }

    pub fn invalidate_scope(&mut self, project: &str, round_id: &str, item_id: Option<&str>) {
        let matches = |p: &str, r: &str, i: &str| {
            p == project && r == round_id && item_id.is_none_or(|target| target == i)
        };
        self.active
            .retain(|_, e| !matches(&e.key.project_id, &e.key.round_id, &e.key.item_id));
        self.credited
            .retain(|k| !matches(&k.project_id, &k.round_id, &k.item_id));
    }

    pub fn propose_still(
        &mut self,
        view: Uuid,
        proposal: StillProposal,
        now: Instant,
    ) -> ProposalOutcome {
        let motion = self
            .verified
            .get(&proposal.key.original())
            .copied()
            .unwrap_or(MotionKind::Still);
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
        if !self.verified.contains_key(&key.original()) {
            self.active.insert(
                slot,
                ActiveDwell {
                    key: key.clone(),
                    started_at: None,
                    required: None,
                    motion,
                },
            );
            return ProposalOutcome::NeedsVerification(key);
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
            self.credited.remove(&key);
            return None;
        };
        self.record_verified_original(key.original(), motion);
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

    fn effective_reduce_motion(&self) -> bool {
        self.reduce_motion || crate::platform::lifecycle::reduce_motion()
    }

    fn window_inspectable(&self, view: Uuid) -> bool {
        self.windows
            .get(&view)
            .copied()
            .is_some_and(|vis| vis.inspectable(self.session_locked, self.app_occluded))
    }

    fn promote_slot(&mut self, slot: &(Uuid, SlotKey), now: Instant) -> Option<CreditKey> {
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

    fn interrupt_window(&mut self, view: Uuid, now: Instant) {
        let slots: Vec<_> = self
            .active
            .keys()
            .filter(|(owner, _)| *owner == view)
            .cloned()
            .collect();
        for slot in slots {
            if !self.session_locked {
                self.promote_slot(&slot, now);
            }
            if let Some(entry) = self.active.get_mut(&slot) {
                entry.started_at = None;
            }
        }
    }

    fn start_waiting_on_window(&mut self, view: Uuid, now: Instant) {
        if !self.window_inspectable(view) {
            return;
        }
        let reduce = self.effective_reduce_motion();
        for ((owner, _), entry) in &mut self.active {
            if *owner == view
                && entry.started_at.is_none()
                && self.verified.contains_key(&entry.key.original())
            {
                entry.required = entry.motion.required_dwell(reduce);
                if entry.required.is_some() {
                    entry.started_at = Some(now);
                }
            }
        }
    }

    fn start_all_waiting(&mut self, now: Instant) {
        let views: Vec<_> = self.windows.keys().copied().collect();
        for view in views {
            self.start_waiting_on_window(view, now);
        }
    }
}
