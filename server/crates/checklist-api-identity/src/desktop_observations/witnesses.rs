//! Bounded, self-pruning in-flight authority witness tracking for delivery hint SSE streams.

use super::{HINTS_PATH, machine_header};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use checklist_api_base::stream::SEND_BUDGET;
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::desktop_observations::{HintAuthority, HintIdentity, HintScope};
use serde::Deserialize;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};
use uuid::Uuid;

const MAX_WITNESSES: usize = 64;

pub fn inactive_hint_router(identity: Arc<HintIdentity>) -> Router {
    Router::new()
        .route(HINTS_PATH, post(inactive))
        .layer(DefaultBodyLimit::max(1024))
        .with_state(identity)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inactive {
    recipient_session_id: Uuid,
    message_id: Uuid,
}

async fn inactive(
    State(identity): State<Arc<HintIdentity>>,
    headers: HeaderMap,
    Json(i): Json<Inactive>,
) -> StatusCode {
    let Some(bearer) = machine_header(&headers) else {
        return StatusCode::UNAUTHORIZED;
    };
    let (s, m) = (i.recipient_session_id, i.message_id);
    if s.is_nil() || m.is_nil() {
        return StatusCode::BAD_REQUEST;
    }
    match identity.inactive_delivery_hint(bearer, s, m).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(AuthError::Unauthenticated) => StatusCode::UNAUTHORIZED,
        Err(AuthError::Store(Error::Unauthorized)) => StatusCode::FORBIDDEN,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

pub async fn check_transport(
    id: Arc<HintIdentity>,
    scope: Arc<HintScope>,
    bearer: Arc<str>,
    witnesses: WitnessTracker<HintAuthority>,
) -> bool {
    let Some((proofs, generation)) = witnesses.snapshot_for_check() else {
        return false;
    };
    let ok = id
        .check_delivery_hint_transport(&bearer, &scope, &proofs)
        .await
        .is_ok();
    if ok {
        witnesses.mark_checked(generation);
    }
    ok
}

pub struct WitnessTracker<T: Clone + PartialEq + Send + 'static>(Arc<Mutex<WitnessState<T>>>);

impl<T: Clone + PartialEq + Send + 'static> Clone for WitnessTracker<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Clone + PartialEq + Send + 'static> Default for WitnessTracker<T> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(WitnessState {
            active: Vec::new(),
            flushing: VecDeque::new(),
            next_gen: 0,
            checked_gen: 0,
            overflowed: false,
        })))
    }
}

struct WitnessState<T> {
    active: Vec<(T, usize)>,
    flushing: VecDeque<(T, u64, Instant)>,
    next_gen: u64,
    checked_gen: u64,
    overflowed: bool,
}

struct WitnessFrame<T: Clone + PartialEq + Send + 'static> {
    bytes: Bytes,
    tracker: WitnessTracker<T>,
    authority: T,
}

impl<T: Clone + PartialEq + Send + 'static> Drop for WitnessFrame<T> {
    fn drop(&mut self) {
        self.tracker.release(&self.authority);
    }
}

impl<T: Clone + PartialEq + Send + 'static> AsRef<[u8]> for WitnessFrame<T> {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl<T: Clone + PartialEq + Send + 'static> WitnessState<T> {
    fn enter(&mut self, authority: &T) {
        self.flushing
            .retain(|(_, _, at)| at.elapsed() < SEND_BUDGET);
        if self.overflowed {
            return;
        }
        if let Some((_, count)) = self.active.iter_mut().find(|(a, _)| a == authority) {
            *count += 1;
            return;
        }
        self.flushing.retain(|(a, _, _)| a != authority);
        if self.active.len() + self.flushing.len() >= MAX_WITNESSES {
            self.overflowed = true;
            return;
        }
        self.active.push((authority.clone(), 1));
    }

    fn decrement_active(&mut self, authority: &T) -> bool {
        let Some(i) = self.active.iter().position(|(a, _)| a == authority) else {
            return false;
        };
        if self.active[i].1 > 1 {
            self.active[i].1 -= 1;
            return true;
        }
        self.active.remove(i);
        false
    }

    fn snapshot(&mut self) -> Option<(Vec<T>, u64)> {
        self.flushing
            .retain(|(_, _, at)| at.elapsed() < SEND_BUDGET);
        if self.overflowed {
            return None;
        }
        let mut proofs: Vec<T> = self.active.iter().map(|(a, _)| a.clone()).collect();
        for (a, _, _) in &self.flushing {
            push_unique(&mut proofs, a);
        }
        Some((proofs, self.next_gen))
    }
}

fn push_unique<T: Clone + PartialEq>(dst: &mut Vec<T>, item: &T) {
    if !dst.contains(item) {
        dst.push(item.clone());
    }
}

impl<T: Clone + PartialEq + Send + 'static> WitnessTracker<T> {
    pub fn guard_frame(&self, bytes: Bytes, authority: T) -> Bytes {
        if let Ok(mut s) = self.0.lock() {
            s.enter(&authority);
        }
        Bytes::from_owner(WitnessFrame {
            bytes,
            tracker: self.clone(),
            authority,
        })
    }

    fn release(&self, authority: &T) {
        let Ok(mut s) = self.0.lock() else {
            return;
        };
        s.flushing.retain(|(_, _, at)| at.elapsed() < SEND_BUDGET);
        if s.decrement_active(authority) || s.overflowed {
            return;
        }
        s.next_gen = s.next_gen.wrapping_add(1);
        let dropped_gen = s.next_gen;
        s.flushing.retain(|(a, _, _)| a != authority);
        if s.active.len() + s.flushing.len() >= MAX_WITNESSES {
            s.overflowed = true;
            return;
        }
        s.flushing
            .push_back((authority.clone(), dropped_gen, Instant::now()));
    }

    fn snapshot_for_check(&self) -> Option<(Vec<T>, u64)> {
        self.0.lock().ok()?.snapshot()
    }

    fn mark_checked(&self, generation: u64) {
        if let Ok(mut s) = self.0.lock() {
            s.checked_gen = s.checked_gen.max(generation);
        }
    }

    pub fn note_written(&self) {
        if let Ok(mut s) = self.0.lock() {
            let checked = s.checked_gen;
            s.flushing
                .retain(|(_, g, at)| *g > checked && at.elapsed() < SEND_BUDGET);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn witness_tracker_prunes_delivered_frames_and_survives_over_64_distinct_authorities() {
        let tracker = WitnessTracker::<String>::default();
        for idx in 0..100 {
            let auth = format!("authority-{idx}");
            let frame =
                tracker.guard_frame(Bytes::from_static(b"event: delivery\n\n"), auth.clone());
            let (active, _) = tracker.snapshot_for_check().unwrap();
            assert_eq!(active, vec![auth.clone()]);
            drop(frame);
            let (flushing, checked_gen) = tracker.snapshot_for_check().unwrap();
            assert_eq!(flushing, vec![auth]);
            tracker.mark_checked(checked_gen);
            tracker.note_written();
            let (after_write, _) = tracker.snapshot_for_check().unwrap();
            assert!(after_write.is_empty());
        }
        for idx in 0..MAX_WITNESSES {
            let frame = tracker.guard_frame(
                Bytes::from_static(b"event: delivery\n\n"),
                format!("burst-{idx}"),
            );
            drop(frame);
        }
        let (bounded, _) = tracker.snapshot_for_check().unwrap();
        assert_eq!(bounded.len(), MAX_WITNESSES);
        // Exceeding MAX_WITNESSES while unchecked/unwritten frames remain must fail closed
        // instead of silently evicting an unverified witness.
        let overflow = tracker.guard_frame(
            Bytes::from_static(b"event: delivery\n\n"),
            "burst-overflow".to_owned(),
        );
        assert!(tracker.snapshot_for_check().is_none());
        drop(overflow);
        tracker.note_written();
        assert!(tracker.snapshot_for_check().is_none());
    }
}
