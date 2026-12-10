//! Active conversation session wrapper and resume-or-enroll helper backed by `SessionCache`.

use crate::{Catalogs, Registration, SessionCache, SessionKey};
use checklist_client::commands::{
    BrokerBinding, Error, Machine,
    mcp::channel::{SharedEnrollment, SourceCapture},
};
use serde_json::Value;
use std::{io, sync::Arc};
use tokio::sync::OwnedMutexGuard;
use uuid::Uuid;

/// Active conversation session on one admitted channel. Returns its verified
/// enrollment to `SessionCache` on normal drop unless revoked.
pub struct ActiveSession {
    conversation: Uuid,
    machine: Machine,
    session: Option<SharedEnrollment>,
    _registration: Option<Registration>,
    sessions: Arc<SessionCache>,
    key: SessionKey,
    revoked: bool,
    // Released AFTER `Drop::drop` returns the enrollment to `SessionCache`.
    _ro_lease: Option<OwnedMutexGuard<()>>,
}

impl ActiveSession {
    /// Mark this session revoked so its dropped enrollment is not returned to the cache.
    pub fn revoke(&mut self) {
        self.revoked = true;
        self.session = None;
        self._registration = None;
    }

    /// Borrow the conversation ID, machine handle, and live enrollment for one exchange.
    pub fn parts(&mut self) -> Option<(Uuid, &mut Machine, &mut SharedEnrollment)> {
        Some((self.conversation, &mut self.machine, self.session.as_mut()?))
    }
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        if !self.revoked
            && let Some(session) = self.session.take()
        {
            self.sessions.put(self.key.clone(), session.enrolled);
        }
    }
}

/// Target caches and session key for `resume_or_enroll`.
pub struct ReuseTarget<'a> {
    /// Cached enrolled sessions for this issuer.
    pub sessions: Arc<SessionCache>,
    /// Stored workspace tool catalogs for this issuer.
    pub catalogs: &'a Catalogs,
    /// Cache key `(workspace, scope, conversation)`.
    pub key: SessionKey,
}

enum EnrollmentStep {
    Enroll(Error),
    Catalog(Error),
    Refresh(Error),
}

impl std::fmt::Display for EnrollmentStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Enroll(error) => write!(f, "agent_enrollment: {error}"),
            Self::Catalog(error) => write!(f, "tool_catalog: {error}"),
            Self::Refresh(error) => write!(f, "session_refresh: {error}"),
        }
    }
}

/// A failed fresh enrollment, with the earlier cached enrollment failure if any.
pub struct EnrollmentFailure {
    cached: Option<EnrollmentStep>,
    fresh: EnrollmentStep,
}

impl std::fmt::Display for EnrollmentFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(cached) = &self.cached {
            write!(f, "cached {cached}, ")?;
        }
        write!(f, "fresh {}", self.fresh)
    }
}

/// Resume a cached enrollment for `target.key` (refreshing if due) or enroll a new one,
/// persist the discovered catalog for `workspace`, and return the live `ActiveSession`.
pub async fn resume_or_enroll(
    target: ReuseTarget<'_>,
    machine: Machine,
    binding: &BrokerBinding,
    mut verify: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    make_source: impl Fn() -> Option<Arc<dyn SourceCapture>>,
    register: impl FnOnce(&SharedEnrollment) -> Option<Registration>,
) -> Result<(ActiveSession, Vec<Value>), EnrollmentFailure> {
    let ReuseTarget {
        sessions,
        catalogs,
        key,
    } = target;
    let ro_lease = sessions.acquire_read_only_lease(&key).await;
    let (workspace, _, conversation) = key.clone();
    let cached = try_resume(&machine, &sessions, &key, binding, &mut verify, &make_source).await;
    let (session, schemas) = match cached {
        Ok(Some(resumed)) => resumed,
        fallback => enroll_fresh(&machine, binding, &mut verify, make_source())
            .await
            .map_err(|fresh| EnrollmentFailure {
                cached: fallback.err(),
                fresh,
            })?,
    };
    catalogs.remember(&workspace, &schemas);
    let registration = register(&session);
    let active = ActiveSession {
        conversation,
        machine,
        _registration: registration,
        session: Some(session),
        sessions,
        key,
        revoked: false,
        _ro_lease: ro_lease,
    };
    Ok((active, schemas))
}

async fn enroll_fresh(
    machine: &Machine,
    binding: &BrokerBinding,
    verify: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    source: Option<Arc<dyn SourceCapture>>,
) -> Result<(SharedEnrollment, Vec<Value>), EnrollmentStep> {
    let mut session = SharedEnrollment::enroll(machine, binding, verify, source)
        .await
        .map_err(EnrollmentStep::Enroll)?;
    let schemas = session
        .discover(verify)
        .await
        .map_err(EnrollmentStep::Catalog)?;
    Ok((session, schemas))
}

/// Derive the sibling read-only CLI socket path next to `main_socket`.
pub fn read_only_socket_path(main_socket: &std::path::Path) -> io::Result<std::path::PathBuf> {
    let sibling = main_socket.with_file_name("checklist-host-ro.sock");
    if sibling == main_socket {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "main socket collides with read-only socket name",
        ));
    }
    Ok(sibling)
}

/// Accept Unix streams on `listener`, calling `on_stream` for each peer.
pub fn accept_loop(
    listener: &std::os::unix::net::UnixListener,
    pause: std::time::Duration,
    on_stream: &(impl Fn(std::os::unix::net::UnixStream) + Send + Sync),
) {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => on_stream(stream),
            Err(error) => {
                eprintln!("checklist-container-host: accept failed: {error}");
                std::thread::sleep(pause);
            }
        }
    }
}

/// Spawn a background thread running `accept_loop` on `listener`.
pub fn spawn_accept(
    name: &str,
    listener: std::os::unix::net::UnixListener,
    pause: std::time::Duration,
    on_stream: impl Fn(std::os::unix::net::UnixStream) + Send + Sync + 'static,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || accept_loop(&listener, pause, &on_stream))?;
    Ok(())
}

async fn try_resume(
    machine: &Machine,
    sessions: &SessionCache,
    key: &SessionKey,
    binding: &BrokerBinding,
    verify: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    make_source: &impl Fn() -> Option<Arc<dyn SourceCapture>>,
) -> Result<Option<(SharedEnrollment, Vec<Value>)>, EnrollmentStep> {
    let Some(enrolled) = sessions.take(key, binding) else {
        return Ok(None);
    };
    let mut session = SharedEnrollment::new(enrolled, make_source());
    session
        .refresh_if_due(machine, verify)
        .await
        .map_err(EnrollmentStep::Refresh)?;
    let schemas = session
        .discover(verify)
        .await
        .map_err(EnrollmentStep::Catalog)?;
    Ok(Some((session, schemas)))
}
