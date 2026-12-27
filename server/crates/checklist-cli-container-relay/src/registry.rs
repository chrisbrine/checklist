//! Which live shim channel and provider process serve each enrolled session.

use crate::{
    pickup,
    t3::{Limits, Outcome, Pickup, Preflight},
};
use checklist_client::commands::Session;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Instant,
};
use tokio::sync::watch;
use uuid::Uuid;

/// One live channel that serves a session: the shim and its provider parent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Serving {
    /// The shim process (host PID namespace) of the channel.
    pub shim_pid: i32,
    /// The provider process (Claude Code or Codex) that started the shim.
    pub provider_pid: i32,
    /// Start time in host clock ticks, from admission.
    pub provider_start: u64,
    /// Docker ID pinned at admission.
    pub container_id: String,
    /// Whether this is the configured T3 container.
    pub t3_container: bool,
    /// Provider identified at admission.
    pub provider: Provider,
    /// Current session authorization generation.
    pub generation: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
    Gemini,
}

/// The sessions of all live channels on this host, shared by the channel threads and
/// the hint consumers.
#[derive(Clone, Default)]
pub struct Registry {
    live: Arc<Mutex<Live>>,
    pub(crate) limits: Arc<Limits>,
}

#[derive(Default)]
struct Live {
    next: u64,
    sessions: BTreeMap<Uuid, Channels>,
}

type LiveHandle = (String, watch::Receiver<Session>);

struct Channels {
    generation: i64,
    by_id: BTreeMap<u64, (Serving, Option<LiveHandle>)>,
}

impl Channels {
    fn current(&self) -> impl Iterator<Item = &Serving> {
        self.by_id
            .values()
            .filter(|(s, _)| s.generation == self.generation)
            .map(|(s, _)| s)
    }

    fn live_for(&self, cid: &str, pid: i32, start: u64) -> Option<&LiveHandle> {
        self.by_id.values().find_map(|(s, ls)| {
            let ok = s.generation == self.generation
                && s.container_id == cid
                && s.provider_pid == pid
                && s.provider_start == start;
            ok.then_some(ls.as_ref()).flatten()
        })
    }
}

impl Live {
    fn still_serves(&self, session: Uuid, serving: &Serving) -> bool {
        self.sessions
            .get(&session)
            .is_some_and(|channels| channels.current().any(|channel| channel == serving))
    }
}

impl Registry {
    pub fn register(&self, session: Uuid, serving: Serving) -> Registration {
        self.register_with_live(session, serving, None)
    }

    pub fn register_with_live(
        &self,
        session: Uuid,
        serving: Serving,
        live_session: Option<LiveHandle>,
    ) -> Registration {
        let mut live = lock(&self.live);
        let id = live.next;
        live.next += 1;
        let channels = live.sessions.entry(session).or_insert_with(|| Channels {
            generation: serving.generation,
            by_id: BTreeMap::new(),
        });
        channels.generation = channels.generation.max(serving.generation);
        self.limits.generation_changed(session, channels.generation);
        channels.by_id.insert(id, (serving, live_session));
        Registration {
            live: Arc::clone(&self.live),
            session,
            id,
        }
    }

    pub fn live_sessions_for_provider(
        &self,
        cid: &str,
        pid: i32,
        start: u64,
    ) -> Vec<(Uuid, String, watch::Receiver<Session>)> {
        lock(&self.live)
            .sessions
            .iter()
            .filter_map(|(&sid, ch)| {
                ch.live_for(cid, pid, start)
                    .map(|(ws, rx)| (sid, ws.clone(), rx.clone()))
            })
            .collect()
    }

    /// The live channels that serve `session`, oldest first; empty when none does.
    pub(crate) fn serving(&self, session: Uuid) -> Vec<Serving> {
        lock(&self.live)
            .sessions
            .get(&session)
            .map(|channels| channels.current().cloned().collect())
            .unwrap_or_default()
    }

    pub(crate) fn still_serves(&self, session: Uuid, serving: &Serving) -> bool {
        lock(&self.live).still_serves(session, serving)
    }

    pub(crate) fn reserve_wake<'a>(
        &'a self,
        serving: &Serving,
        thread: &'a str,
        pickup: Pickup,
    ) -> Result<Preflight<'a>, Outcome> {
        // Register and reserve both hold this lock before touching the wake limit.
        let live = lock(&self.live);
        if !live.still_serves(pickup.session, serving) {
            return Err(Outcome::ProcessChanged);
        }
        self.limits
            .reserve_if_live(thread, Instant::now(), pickup, |session| {
                live.sessions.contains_key(&session)
            })
    }

    pub(crate) fn confirm_wake(
        &self,
        session: Uuid,
        serving: &Serving,
        preflight: Preflight<'_>,
    ) -> Result<(), Outcome> {
        let live = lock(&self.live);
        if !live.still_serves(session, serving) {
            return Err(Outcome::ProcessChanged);
        }
        preflight.confirm()
    }

    /// Observe a successful provider inbox read or explicit acknowledgment.
    pub fn observe_pickup(&self, session: Uuid, generation: i64, tool: &str, reply: &Value) {
        let pickups = pickup::from_reply(session, generation, tool, reply);
        if !pickups.is_empty() {
            self.limits.picked_up(&pickups);
        }
    }
}

/// One channel's claim on a session. Drop it when the channel ends or the session is
/// revoked on that channel.
pub struct Registration {
    live: Arc<Mutex<Live>>,
    session: Uuid,
    id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut live = lock(&self.live);
        let Some(channels) = live.sessions.get_mut(&self.session) else {
            return;
        };
        channels.by_id.remove(&self.id);
        if channels.by_id.is_empty() {
            live.sessions.remove(&self.session);
        }
    }
}

/// Each change to `Live` is complete before a panic could happen, so a poisoned lock
/// still holds a consistent map.
fn lock(live: &Mutex<Live>) -> MutexGuard<'_, Live> {
    live.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
