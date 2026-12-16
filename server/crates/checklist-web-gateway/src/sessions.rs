use axum::http::StatusCode;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Semaphore, time::Instant};
use tokio_util::sync::CancellationToken;

use crate::{Result, wire};

const MAX_SESSIONS: usize = 64;
const IDLE: Duration = Duration::from_secs(15 * 60);
const ABSOLUTE: Duration = Duration::from_secs(8 * 60 * 60);

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<String, Arc<Session>>>);

pub(crate) struct Session {
    login: String,
    pub(crate) csrf: String,
    pub(crate) upstream_id: String,
    absolute: Instant,
    idle: Mutex<Instant>,
    pub(crate) streams: Arc<Semaphore>,
    pub(crate) revoked: CancellationToken,
}

impl Sessions {
    /// An `exclusive` login (the diagnostic probe) keeps at most one live session:
    /// a new one revokes the earlier one, so the probe never crowds out the owner.
    pub(crate) fn establish(
        &self,
        cookie: Option<&str>,
        login: &str,
        exclusive: bool,
    ) -> Result<(String, Arc<Session>), StatusCode> {
        let mut sessions = self.0.lock().expect("session store lock");
        let now = Instant::now();
        sessions.retain(|_, session| session.active(now));
        if let Some((token, session)) = cookie.and_then(|token| sessions.get_key_value(token)) {
            session.admit(login, now, true)?;
            return Ok((token.clone(), session.clone()));
        }
        if exclusive {
            revoke_login(&mut sessions, login);
        }
        if sessions.len() >= MAX_SESSIONS {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let invalid = StatusCode::SERVICE_UNAVAILABLE;
        let token = wire::random::<32>().map_err(|_| invalid)?;
        let session = Arc::new(Session::new(login, now).map_err(|_| invalid)?);
        if sessions.contains_key(&token) {
            return Err(invalid);
        }
        sessions.insert(token.clone(), session.clone());
        Ok((token, session))
    }

    pub(crate) fn get(
        &self,
        cookie: Option<&str>,
        login: &str,
        renew: bool,
    ) -> Result<Arc<Session>, StatusCode> {
        let sessions = self.0.lock().expect("session store lock");
        let session = cookie
            .and_then(|token| sessions.get(token))
            .ok_or(StatusCode::UNAUTHORIZED)?;
        session.admit(login, Instant::now(), renew)?;
        Ok(session.clone())
    }
}

/// Revoke and forget every session of `login`.
fn revoke_login(sessions: &mut HashMap<String, Arc<Session>>, login: &str) {
    for (_, earlier) in sessions.extract_if(|_, session| session.login == login) {
        earlier.revoked.cancel();
    }
}

impl Session {
    fn new(login: &str, now: Instant) -> Result<Self> {
        Ok(Self {
            login: login.to_owned(),
            csrf: wire::random::<32>()?,
            upstream_id: wire::random::<16>()?,
            absolute: now + ABSOLUTE,
            idle: Mutex::new(now + IDLE),
            streams: Arc::new(Semaphore::new(2)),
            revoked: CancellationToken::new(),
        })
    }

    fn admit(&self, login: &str, now: Instant, renew: bool) -> Result<(), StatusCode> {
        if self.login != login {
            return Err(StatusCode::FORBIDDEN);
        }
        let mut idle = self.idle.lock().expect("session idle lock");
        if self.revoked.is_cancelled() || now >= self.absolute.min(*idle) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if renew {
            *idle = now + IDLE;
        }
        Ok(())
    }

    fn active(&self, now: Instant) -> bool {
        !self.revoked.is_cancelled() && now < self.expiry()
    }

    pub(crate) fn expiry(&self) -> Instant {
        self.absolute
            .min(*self.idle.lock().expect("session idle lock"))
    }
}
