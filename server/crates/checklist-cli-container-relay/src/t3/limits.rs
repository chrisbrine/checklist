use super::Outcome;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use uuid::Uuid;

const COOLDOWN: Duration = Duration::from_secs(300);
const OUTSTANDING_TTL: Duration = Duration::from_secs(3600);
const MAX_TRACKED: usize = 4096;
#[derive(Clone, Copy)]
pub(crate) struct Pickup {
    pub(crate) session: Uuid,
    pub(crate) generation: i64,
    pub(crate) delivery: Uuid,
    pub(crate) message: Uuid,
}
impl Pickup {
    fn matches(self, read: &Self) -> bool {
        self.session == read.session
            && self.message == read.message
            && (self.generation < read.generation
                || (self.generation == read.generation && self.delivery == read.delivery))
    }
}
struct Attempt {
    started: Instant,
    state: State,
}
#[derive(Clone, Copy)]
enum State {
    Checking(Option<Pickup>),
    Sending(Option<Pickup>),
    Outstanding(Pickup),
    Closed,
}
impl State {
    fn clear_if(&mut self, finished: impl FnOnce(Pickup) -> bool) {
        let (pending, cleared) = match *self {
            Self::Checking(p) => (p, Self::Checking(None)),
            Self::Sending(p) => (p, Self::Sending(None)),
            Self::Outstanding(p) => (Some(p), Self::Closed),
            Self::Closed => return,
        };
        if pending.is_some_and(finished) {
            *self = cleared;
        }
    }
}
pub(crate) struct Limits {
    pub(super) activated: OffsetDateTime,
    attempts: Mutex<BTreeMap<String, Attempt>>,
}
pub(crate) struct Preflight<'a> {
    limits: &'a Limits,
    thread: &'a str,
    confirmed: bool,
}
impl Preflight<'_> {
    pub(crate) fn confirm(mut self) -> Result<(), Outcome> {
        let mut map = self
            .limits
            .attempts
            .lock()
            .map_err(|_| Outcome::StateUnavailable)?;
        let a = map.get_mut(self.thread).ok_or(Outcome::StateUnavailable)?;
        let State::Checking(pending) = a.state else {
            return Err(Outcome::StateUnavailable);
        };
        a.state = State::Sending(Some(pending.ok_or(Outcome::AlreadyPickedUp)?));
        a.started = Instant::now();
        self.confirmed = true;
        Ok(())
    }
}
impl Drop for Preflight<'_> {
    fn drop(&mut self) {
        if !self.confirmed
            && let Ok(mut map) = self.limits.attempts.lock()
        {
            map.remove(self.thread);
        }
    }
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            activated: OffsetDateTime::now_utc(),
            attempts: Mutex::default(),
        }
    }
}
impl Limits {
    #[cfg(test)]
    pub(crate) fn reserve<'a>(
        &'a self,
        t: &'a str,
        now: Instant,
        p: Pickup,
    ) -> Result<Preflight<'a>, Outcome> {
        self.reserve_if_live(t, now, p, |_| true)
    }
    pub(crate) fn reserve_if_live<'a>(
        &'a self,
        thread: &'a str,
        now: Instant,
        pickup: Pickup,
        mut live: impl FnMut(Uuid) -> bool,
    ) -> Result<Preflight<'a>, Outcome> {
        let mut map = self
            .attempts
            .lock()
            .map_err(|_| Outcome::StateUnavailable)?;
        eligible(map.get(thread), now, pickup.session, &mut live)?;
        prune_attempts(&mut map, now, &mut live);
        if !map.contains_key(thread) && map.len() >= MAX_TRACKED {
            return Err(Outcome::StateUnavailable);
        }
        let attempt = Attempt {
            started: now,
            state: State::Checking(Some(pickup)),
        };
        map.insert(thread.to_owned(), attempt);
        Ok(Preflight {
            limits: self,
            thread,
            confirmed: false,
        })
    }
    pub(super) fn finish(&self, thread: &str, may_have_sent: bool) {
        if let Ok(mut map) = self.attempts.lock()
            && let Some(a) = map.get_mut(thread)
            && let State::Sending(p) = a.state
        {
            a.state = p
                .filter(|_| may_have_sent)
                .map_or(State::Closed, State::Outstanding);
            a.started = Instant::now();
        }
    }
    pub(crate) fn picked_up(&self, pickups: &[Pickup]) {
        self.clear_if(|p| pickups.iter().any(|r| p.matches(r)));
    }
    pub(crate) fn generation_changed(&self, session: Uuid, generation: i64) {
        self.clear_if(|p| p.session == session && p.generation < generation);
    }
    fn clear_if(&self, finished: impl Fn(Pickup) -> bool) {
        let Ok(mut map) = self.attempts.lock() else {
            return;
        };
        for a in map.values_mut() {
            a.state.clear_if(&finished);
        }
    }
}
fn prune_attempts(
    map: &mut BTreeMap<String, Attempt>,
    now: Instant,
    live: &mut impl FnMut(Uuid) -> bool,
) {
    map.retain(|_, a| {
        let age = now.saturating_duration_since(a.started);
        match a.state {
            State::Closed => age < COOLDOWN,
            State::Outstanding(p) => age < OUTSTANDING_TTL && (age < COOLDOWN || live(p.session)),
            State::Checking(_) | State::Sending(_) => true,
        }
    });
}
fn eligible(
    attempt: Option<&Attempt>,
    now: Instant,
    sid: Uuid,
    live: &mut impl FnMut(Uuid) -> bool,
) -> Result<(), Outcome> {
    let Some(a) = attempt else { return Ok(()) };
    if matches!(a.state, State::Checking(_)) {
        return Err(Outcome::Outstanding);
    }
    let age = now.saturating_duration_since(a.started);
    if age < COOLDOWN {
        return Err(Outcome::Cooldown);
    }
    let mut expired_or_dead =
        |p: Pickup| age >= OUTSTANDING_TTL || (p.session != sid && !live(p.session));
    match a.state {
        State::Closed => Ok(()),
        State::Outstanding(p) if expired_or_dead(p) => Ok(()),
        State::Checking(_) | State::Sending(_) | State::Outstanding(_) => Err(Outcome::Outstanding),
    }
}
#[cfg(test)]
mod tests;
