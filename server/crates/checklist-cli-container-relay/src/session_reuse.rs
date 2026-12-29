//! Active conversation session wrapper and resume-or-enroll helper backed by `SessionCache`.

use crate::{CatalogMode, Catalogs, EnrollRefusal, Registration, SessionCache, SessionKey};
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
    parent_identity: Option<(Uuid, i64)>,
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
        if let Some(identity) = self.parent_identity.take() {
            self.sessions.forget_parent(&self.key, identity);
        }
        self.session = None;
        self._registration = None;
    }

    /// Remember the verified root issued by a successful enrollment or resume.
    pub fn record_parent(&mut self, session: Uuid, generation: i64) {
        if self.key.2.subagent.is_none() && !self.key.1.ends_with(":ro") {
            let identity = (session, generation);
            self.sessions.remember_parent(&self.key, identity);
            self.parent_identity = Some(identity);
        }
    }

    /// Borrow the conversation ID, machine handle, and live enrollment for one exchange.
    pub fn parts(&mut self) -> Option<(Uuid, &mut Machine, &mut SharedEnrollment)> {
        Some((
            self.key.2.conversation,
            &mut self.machine,
            self.session.as_mut()?,
        ))
    }
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        if !self.revoked
            && let Some(session) = self.session.take()
        {
            self.sessions
                .put(&self.key, session.enrolled, self.parent_identity);
        }
    }
}

/// Target caches and session key for `resume_or_enroll`.
pub struct ReuseTarget<'a> {
    /// Cached enrolled sessions for this issuer.
    pub sessions: Arc<SessionCache>,
    /// Stored workspace tool catalogs for this issuer.
    pub catalogs: &'a Catalogs,
    /// Cache key `(workspace, scope, target)`.
    pub key: SessionKey,
    /// How this enrollment updates the workspace's persisted `catalog.json` (CL-903).
    pub catalog_mode: CatalogMode,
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

impl EnrollmentFailure {
    /// Whether the fresh enrollment failed with an agent-enrollment auth refusal
    /// that can indicate a revoked or stale parent session.
    fn may_be_stale_parent(&self) -> bool {
        matches!(
            &self.fresh,
            EnrollmentStep::Enroll(Error::Http(status)) if matches!(status.as_u16(), 401 | 403)
        )
    }
}

impl From<EnrollmentFailure> for EnrollRefusal {
    fn from(failure: EnrollmentFailure) -> Self {
        Self {
            stale_parent: failure.may_be_stale_parent(),
            ..Self::other(failure)
        }
    }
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
/// persist the discovered catalog for `workspace`, and return the live `ActiveSession`
/// with the shared copy of that catalog, interned once for this enrollment.
pub async fn resume_or_enroll(
    target: ReuseTarget<'_>,
    machine: Machine,
    binding: &BrokerBinding,
    mut verify: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    make_source: impl Fn() -> Option<Arc<dyn SourceCapture>>,
    register: impl FnOnce(&SharedEnrollment) -> Option<Registration>,
) -> Result<(ActiveSession, Arc<[Value]>), EnrollmentFailure> {
    let ReuseTarget {
        sessions,
        catalogs,
        key,
        catalog_mode,
    } = target;
    let ro_lease = sessions.acquire_read_only_lease(&key).await;
    let cached = try_resume(
        &machine,
        &sessions,
        &key,
        binding,
        &mut verify,
        &make_source,
    )
    .await;
    let (session, schemas) = match cached {
        Ok(Some(resumed)) => resumed,
        fallback => enroll_fresh(&machine, binding, &mut verify, make_source())
            .await
            .map_err(|fresh| EnrollmentFailure {
                cached: fallback.err(),
                fresh,
            })?,
    };
    let schemas = catalogs.remember_with_mode(&key.0, schemas, catalog_mode);
    let registration = register(&session);
    let active = ActiveSession {
        parent_identity: None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    #[test]
    fn only_enrollment_auth_refusals_can_invalidate_a_cached_parent() {
        let failure = |fresh| EnrollmentFailure {
            cached: None,
            fresh,
        };
        assert!(
            failure(EnrollmentStep::Enroll(Error::Http(
                StatusCode::UNAUTHORIZED
            )))
            .may_be_stale_parent()
        );
        assert!(
            failure(EnrollmentStep::Enroll(Error::Http(StatusCode::FORBIDDEN)))
                .may_be_stale_parent()
        );
        assert!(
            !failure(EnrollmentStep::Enroll(Error::Http(
                StatusCode::SERVICE_UNAVAILABLE
            )))
            .may_be_stale_parent()
        );
        assert!(!failure(EnrollmentStep::Enroll(Error::Network)).may_be_stale_parent());
        assert!(
            !failure(EnrollmentStep::Catalog(Error::Http(
                StatusCode::UNAUTHORIZED
            )))
            .may_be_stale_parent()
        );
        assert!(!failure(EnrollmentStep::Catalog(Error::Network)).may_be_stale_parent());
    }
}
