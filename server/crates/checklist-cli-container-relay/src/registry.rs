//! Which live shim channel and provider process serve each enrolled session.

use crate::pickup;
use crate::t3::{Limits, Outcome, Pickup, Preflight};
use checklist_client::commands::Session;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;
use tokio::sync::watch;
use uuid::Uuid;

/// One live channel serving a session: host-namespace shim/provider PIDs, start ticks,
/// pinned Docker container ID, T3 flag, provider kind, and authorization generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Serving {
    pub shim_pid: i32,
    pub provider_pid: i32,
    pub provider_start: u64,
    pub container_id: String,
    pub t3_container: bool,
    pub provider: Provider,
    pub generation: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
    Gemini,
}

/// Live channel sessions on this host, shared by channel threads and hint consumers.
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
        let g = self.generation;
        self.by_id
            .values()
            .filter_map(move |(s, _)| (s.generation == g).then_some(s))
    }

    fn live_for(&self, key: (&str, i32, u64)) -> Option<&LiveHandle> {
        self.by_id.values().find_map(|(s, ls)| {
            let ok = s.generation == self.generation
                && (s.container_id.as_str(), s.provider_pid, s.provider_start) == key;
            ok.then_some(ls.as_ref()).flatten()
        })
    }
}

impl Live {
    fn still_serves(&self, session: Uuid, serving: &Serving) -> bool {
        self.sessions
            .get(&session)
            .is_some_and(|ch| ch.current().any(|c| c == serving))
    }
}

impl Registry {
    #[cfg(test)]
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
        let ch = live.sessions.entry(session).or_insert_with(|| Channels {
            generation: serving.generation,
            by_id: BTreeMap::new(),
        });
        ch.generation = ch.generation.max(serving.generation);
        self.limits.generation_changed(session, ch.generation);
        ch.by_id.insert(id, (serving, live_session));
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
        let key = (cid, pid, start);
        let live = lock(&self.live);
        live.sessions
            .iter()
            .filter_map(|(&sid, ch)| ch.live_for(key).map(|(w, rx)| (sid, w.clone(), rx.clone())))
            .collect()
    }

    pub(crate) fn serving(&self, session: Uuid) -> Vec<Serving> {
        lock(&self.live)
            .sessions
            .get(&session)
            .map_or_else(Vec::new, |c| c.current().cloned().collect())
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
        let live = lock(&self.live);
        if !live.still_serves(pickup.session, serving) {
            return Err(Outcome::ProcessChanged);
        }
        self.limits
            .reserve_if_live(thread, Instant::now(), pickup, |s| {
                live.sessions.contains_key(&s)
            })
    }

    pub(crate) fn confirm_wake(
        &self,
        session: Uuid,
        serving: &Serving,
        preflight: Preflight<'_>,
    ) -> Result<(), Outcome> {
        if !lock(&self.live).still_serves(session, serving) {
            return Err(Outcome::ProcessChanged);
        }
        preflight.confirm()
    }

    pub fn observe_pickup(&self, session: Uuid, generation: i64, tool: &str, reply: &Value) {
        let pickups = pickup::from_reply(session, generation, tool, reply);
        if !pickups.is_empty() {
            self.limits.picked_up(&pickups);
        }
    }
}

/// One channel's claim on a session; dropped on channel end or revocation.
pub struct Registration {
    live: Arc<Mutex<Live>>,
    session: Uuid,
    id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut live = lock(&self.live);
        let Some(ch) = live.sessions.get_mut(&self.session) else {
            return;
        };
        ch.by_id.remove(&self.id);
        if ch.by_id.is_empty() {
            live.sessions.remove(&self.session);
        }
    }
}

fn lock(live: &Mutex<Live>) -> MutexGuard<'_, Live> {
    live.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
