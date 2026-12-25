use super::{Enrollment, Mcp, SourceCapture};
use crate::commands::Error;
use reqwest::StatusCode;
use serde_json::Value;
use std::{io, sync::Arc, time::Duration};
use tokio::time::timeout;

/// Wall bound for one live native binding confirmation (`Supervisor::check` 5 s + rollout proof 1.5 s).
const CONFIRM_BUDGET: Duration = Duration::from_secs(7);

pub(super) fn update_session(mcp: &mut Mcp, enrolled: &Enrollment) {
    mcp.session = enrolled.session.clone();
    // `send` drops the value when no capture listens; the next capture needs it (CL-875).
    mcp.live_session.send_replace(enrolled.session.clone());
    mcp.catalog.clear();
    mcp.bound_project = None;
}

pub(crate) struct LiveBinding<'a, V> {
    pub(in crate::commands::mcp) source: Option<&'a Arc<dyn SourceCapture>>,
    pub(in crate::commands::mcp) bound_project: Option<&'a str>,
    pub(super) lost: bool,
    supervisor: &'a mut V,
    local_failure: Option<&'static str>,
}

impl<'a, V: AsyncFnMut(bool) -> io::Result<Option<Value>>> LiveBinding<'a, V> {
    pub(in crate::commands::mcp) fn new(
        source: Option<&'a Arc<dyn SourceCapture>>,
        supervisor: &'a mut V,
    ) -> Self {
        Self {
            source,
            bound_project: None,
            lost: false,
            supervisor,
            local_failure: None,
        }
    }

    pub(in crate::commands::mcp) fn with_bound_project(mut self, project: Option<&'a str>) -> Self {
        self.bound_project = project;
        self
    }

    pub(crate) async fn verify(&mut self) -> Result<(), Error> {
        self.confirm(false).await?;
        if self
            .source
            .is_some_and(|capture| capture.verify_launch().is_err())
        {
            self.lost = true;
            self.local_failure = Some("local file staging proof failed");
            return Err(Error::Http(StatusCode::FORBIDDEN));
        }
        Ok(())
    }

    /// Bootstrap diagnostics distinguish local proof failures from upstream status.
    pub(super) fn bootstrap_error(&self, error: Error) -> Error {
        self.local_failure.map_or(error, Error::Protocol)
    }

    pub(in crate::commands::mcp) fn fence_http(&mut self, error: &Error) {
        self.lost |= matches!(
            error,
            Error::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        );
    }

    /// Clear a stale-token auth fence only when local native proof never failed.
    pub(super) fn clear_rotated_auth(&mut self) {
        if self.local_failure.is_none() {
            self.lost = false;
        }
    }

    pub(crate) async fn send<T>(
        &mut self,
        effect: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        self.verify().await?;
        self.observe_issuer(effect.await)
    }

    pub(in crate::commands::mcp) async fn send_read<T>(
        &mut self,
        effect: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        self.confirm(false).await?;
        self.observe_issuer(effect.await)
    }

    pub(crate) fn observe_issuer<T>(&mut self, result: Result<T, Error>) -> Result<T, Error> {
        self.lost |= matches!(result, Err(Error::Http(StatusCode::UNAUTHORIZED)));
        result
    }

    pub(super) async fn confirm(&mut self, reenroll: bool) -> Result<Option<Value>, Error> {
        if self.lost {
            return Err(Error::Http(StatusCode::FORBIDDEN));
        }
        if let Ok(Ok(value)) = timeout(CONFIRM_BUDGET, (self.supervisor)(reenroll)).await {
            return Ok(value);
        }
        self.lost = true;
        self.local_failure = Some("local native proof failed");
        Err(Error::Http(StatusCode::FORBIDDEN))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn bootstrap_diagnostic_distinguishes_local_proof_from_upstream_forbidden() {
        let forbidden = Error::Http(StatusCode::FORBIDDEN);
        let mut healthy = async |_| Ok(None);
        let mut binding = LiveBinding::new(None, &mut healthy);
        binding.verify().await.unwrap();
        assert_eq!(binding.bootstrap_error(forbidden.clone()), forbidden);

        let mut failed = async |_| Err(io::Error::other("unverified"));
        let mut binding = LiveBinding::new(None, &mut failed);
        let error = binding.verify().await.unwrap_err();
        assert_eq!(error, forbidden);
        assert_eq!(
            binding.bootstrap_error(error),
            Error::Protocol("local native proof failed"),
        );
    }
    #[tokio::test]
    async fn staged_writes_check_the_binding_at_send_and_fence_later_effects() {
        let current = AtomicBool::new(true);
        let mut supervisor = |_| std::future::ready(observe(&current));
        let mut check = LiveBinding::new(None, &mut supervisor);
        let reply = check
            .send(std::future::ready(Ok("reserved")))
            .await
            .unwrap();
        assert_eq!(reply, "reserved");
        current.store(false, Ordering::SeqCst);
        refused_effect(&mut check).await;
        current.store(true, Ordering::SeqCst);
        refused_effect(&mut check).await;
    }

    fn observe(current: &AtomicBool) -> io::Result<Option<Value>> {
        current
            .load(Ordering::SeqCst)
            .then_some(None)
            .ok_or_else(|| io::Error::other("fixture launch ended"))
    }

    async fn refused_effect(
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) {
        let reply: Result<(), Error> = check
            .send(async { panic!("unverified effect executed") })
            .await;
        assert!(matches!(reply, Err(Error::Http(StatusCode::FORBIDDEN))));
    }
}
