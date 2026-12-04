use super::{FRAME_WRITE_BUDGET, SourceCapture};
use crate::commands::Error;
use reqwest::StatusCode;
use serde_json::Value;
use std::{
    future::poll_fn,
    io,
    pin::{Pin, pin},
    sync::Arc,
    task::{Poll, ready},
};
use tokio::{io::AsyncBufRead, time::timeout};

pub(crate) struct LiveBinding<'a, V> {
    pub(super) source: Option<&'a Arc<dyn SourceCapture>>,
    pub(super) lost: bool,
    supervisor: &'a mut V,
}

impl<'a, V: AsyncFnMut(bool) -> io::Result<Option<Value>>> LiveBinding<'a, V> {
    pub(in crate::commands::mcp) fn new(
        source: Option<&'a Arc<dyn SourceCapture>>,
        supervisor: &'a mut V,
    ) -> Self {
        Self {
            source,
            lost: false,
            supervisor,
        }
    }

    pub(crate) async fn verify(&mut self) -> Result<(), Error> {
        self.confirm(false).await?;
        if self
            .source
            .is_some_and(|capture| capture.verify_launch().is_err())
        {
            self.lost = true;
            return Err(Error::Http(StatusCode::FORBIDDEN));
        }
        Ok(())
    }

    pub(in crate::commands::mcp) fn fence_http(&mut self, error: &Error) {
        self.lost |= matches!(
            error,
            Error::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        );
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
        if let Ok(Ok(value)) = timeout(FRAME_WRITE_BUDGET, (self.supervisor)(reenroll)).await {
            return Ok(value);
        }
        self.lost = true;
        Err(Error::Http(StatusCode::FORBIDDEN))
    }
}

pub(super) async fn while_shim_idle<T>(
    reader: &mut (impl AsyncBufRead + Unpin),
    effect: impl Future<Output = T>,
) -> Option<T> {
    let mut effect = pin!(effect);
    // EOF or unexpected input takes priority over an in-flight exchange.
    poll_fn(|cx| {
        drop(ready!(tokio::task::coop::poll_proceed(cx)));
        if Pin::new(&mut *reader).poll_fill_buf(cx).is_ready() {
            return Poll::Ready(None);
        }
        effect.as_mut().poll(cx).map(Some)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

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
