use super::Outcome;
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use time::OffsetDateTime;
use uuid::Uuid;

const COOLDOWN: Duration = Duration::from_secs(300);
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
        // A carry keeps the message and recipient and replaces the delivery ID.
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
            Self::Checking(pending) => (pending, Self::Checking(None)),
            Self::Sending(pending) => (pending, Self::Sending(None)),
            Self::Outstanding(pending) => (Some(pending), Self::Closed),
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
        let mut attempts = self
            .limits
            .attempts
            .lock()
            .map_err(|_| Outcome::StateUnavailable)?;
        let attempt = attempts
            .get_mut(self.thread)
            .ok_or(Outcome::StateUnavailable)?;
        let State::Checking(pending) = attempt.state else {
            return Err(Outcome::StateUnavailable);
        };
        let pickup = pending.ok_or(Outcome::AlreadyPickedUp)?;
        attempt.state = State::Sending(Some(pickup));
        attempt.started = Instant::now();
        self.confirmed = true;
        Ok(())
    }
}

impl Drop for Preflight<'_> {
    fn drop(&mut self) {
        if !self.confirmed
            && let Ok(mut attempts) = self.limits.attempts.lock()
        {
            attempts.remove(self.thread);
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
        thread: &'a str,
        now: Instant,
        pickup: Pickup,
    ) -> Result<Preflight<'a>, Outcome> {
        self.reserve_if_live(thread, now, pickup, |_| true)
    }

    pub(crate) fn reserve_if_live<'a>(
        &'a self,
        thread: &'a str,
        now: Instant,
        pickup: Pickup,
        session_live: impl FnOnce(Uuid) -> bool,
    ) -> Result<Preflight<'a>, Outcome> {
        let mut attempts = self
            .attempts
            .lock()
            .map_err(|_| Outcome::StateUnavailable)?;
        eligible(attempts.get(thread), now, pickup.session, session_live)?;
        attempts.retain(|_, attempt| {
            !matches!(attempt.state, State::Closed)
                || now.duration_since(attempt.started) < COOLDOWN
        });
        if attempts.len() >= MAX_TRACKED {
            return Err(Outcome::StateUnavailable);
        }
        attempts.insert(
            thread.to_owned(),
            Attempt {
                started: now,
                state: State::Checking(Some(pickup)),
            },
        );
        Ok(Preflight {
            limits: self,
            thread,
            confirmed: false,
        })
    }

    pub(super) fn finish(&self, thread: &str, may_have_sent: bool) {
        if let Ok(mut attempts) = self.attempts.lock()
            && let Some(attempt) = attempts.get_mut(thread)
            && let State::Sending(pending) = attempt.state
        {
            attempt.state = pending
                .filter(|_| may_have_sent)
                .map_or(State::Closed, State::Outstanding);
            // Count from the end of the command as well as before it starts.
            attempt.started = Instant::now();
        }
    }

    pub(crate) fn picked_up(&self, pickups: &[Pickup]) {
        self.clear_if(|pending| pickups.iter().any(|read| pending.matches(read)));
    }

    pub(crate) fn generation_changed(&self, session: Uuid, generation: i64) {
        self.clear_if(|pending| pending.session == session && pending.generation < generation);
    }

    fn clear_if(&self, finished: impl Fn(Pickup) -> bool) {
        let Ok(mut attempts) = self.attempts.lock() else {
            return;
        };
        for attempt in attempts.values_mut() {
            attempt.state.clear_if(&finished);
        }
    }
}

fn eligible(
    attempt: Option<&Attempt>,
    now: Instant,
    pickup_session: Uuid,
    session_live: impl FnOnce(Uuid) -> bool,
) -> Result<(), Outcome> {
    let Some(attempt) = attempt else {
        return Ok(());
    };
    if matches!(attempt.state, State::Checking(_)) {
        return Err(Outcome::Outstanding);
    }
    if now.duration_since(attempt.started) < COOLDOWN {
        return Err(Outcome::Cooldown);
    }
    match attempt.state {
        State::Closed => Ok(()),
        State::Outstanding(pending)
            if pending.session != pickup_session && !session_live(pending.session) =>
        {
            Ok(())
        }
        State::Checking(_) | State::Sending(_) | State::Outstanding(_) => Err(Outcome::Outstanding),
    }
}

#[cfg(test)]
mod tests;
