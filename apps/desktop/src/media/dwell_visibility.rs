//! Window visibility, host lock/occlusion transitions, and resume timers for `DwellTracker`.
use super::{
    dwell::DwellTracker,
    dwell_types::{MotionKind, WindowVisibility},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

impl DwellTracker {
    pub fn set_window_visibility(
        &mut self,
        view: Uuid,
        visibility: WindowVisibility,
        now: Instant,
    ) -> Vec<Duration> {
        let was_ok = self.window_inspectable(view);
        self.windows.insert(view, visibility);
        let is_ok = self.window_inspectable(view);
        if was_ok && !is_ok {
            self.interrupt_window(view, now);
            Vec::new()
        } else if !was_ok && is_ok {
            self.start_waiting_on_window(view, now)
        } else {
            Vec::new()
        }
    }

    /// Update host session lock or app occlusion state. Lock never promotes dwell.
    pub fn set_host_state(
        &mut self,
        locked: Option<bool>,
        occluded: Option<bool>,
        now: Instant,
    ) -> Vec<(Uuid, Duration)> {
        let mut resumed = false;
        if let Some(locked) = locked {
            self.session_locked = locked;
            if locked {
                self.clear_active_starts();
            } else {
                resumed = true;
            }
        }
        if let Some(occluded) = occluded
            && self.app_occluded != occluded
        {
            self.app_occluded = occluded;
            if occluded {
                self.interrupt_all_windows(now);
            } else {
                resumed = true;
            }
        }
        if resumed && !self.session_locked && !self.app_occluded {
            self.start_all_waiting(now)
        } else {
            Vec::new()
        }
    }

    pub(super) fn effective_reduce_motion(&self) -> bool {
        self.reduce_motion || crate::platform::lifecycle::reduce_motion()
    }

    pub(super) fn window_inspectable(&self, view: Uuid) -> bool {
        self.windows
            .get(&view)
            .copied()
            .is_some_and(|vis| vis.inspectable(self.session_locked, self.app_occluded))
    }

    fn clear_active_starts(&mut self) {
        for entry in self.active.values_mut() {
            entry.started_at = None;
        }
    }

    fn interrupt_all_windows(&mut self, now: Instant) {
        let views: Vec<_> = self.windows.keys().copied().collect();
        for view in views {
            self.interrupt_window(view, now);
        }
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

    fn start_waiting_on_window(&mut self, view: Uuid, now: Instant) -> Vec<Duration> {
        if !self.window_inspectable(view) {
            return Vec::new();
        }
        let reduce = self.effective_reduce_motion();
        let mut deadlines = Vec::new();
        for ((owner, _), entry) in &mut self.active {
            if *owner == view
                && entry.started_at.is_none()
                && self.verified_targets.contains(&entry.key)
                && self.verified_bytes.contains_key(&entry.key.original())
            {
                entry.required = entry.motion.required_dwell(reduce);
                if let Some(delay) = entry.required {
                    entry.started_at = Some(now);
                    if !deadlines.contains(&delay) {
                        deadlines.push(delay);
                    }
                }
            }
        }
        deadlines
    }

    fn start_all_waiting(&mut self, now: Instant) -> Vec<(Uuid, Duration)> {
        let views: Vec<_> = self.windows.keys().copied().collect();
        let mut scheduled = Vec::new();
        for view in views {
            for delay in self.start_waiting_on_window(view, now) {
                scheduled.push((view, delay));
            }
        }
        scheduled
    }
}

pub(super) fn motion_or_still(cached: Option<MotionKind>) -> MotionKind {
    cached.unwrap_or(MotionKind::Still)
}
