//! Task-local request scope propagated cleanly across polled futures.

use std::{
    any::Any,
    cell::RefCell,
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

struct RequestScope {
    primary_id: usize,
    access: String,
    value: Arc<dyn Any + Send + Sync>,
}

thread_local! {
    static ACTIVE_SCOPE: RefCell<Option<Arc<RequestScope>>> = const { RefCell::new(None) };
}

struct ScopeGuard(Option<Arc<RequestScope>>);

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        let previous = self.0.take();
        ACTIVE_SCOPE.with(|cell| {
            cell.replace(previous);
        });
    }
}

struct ScopedFuture<F> {
    scope: Option<Arc<RequestScope>>,
    future: Pin<Box<F>>,
}

impl<F: Future> Future for ScopedFuture<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let scope = self.scope.clone();
        let _guard = ScopeGuard(ACTIVE_SCOPE.with(|cell| cell.replace(scope)));
        self.future.as_mut().poll(cx)
    }
}

pub fn scope_handle<F: Future>(
    primary_id: usize,
    access: &str,
    value: Arc<dyn Any + Send + Sync>,
    future: F,
) -> impl Future<Output = F::Output> {
    let scope = Some(Arc::new(RequestScope {
        primary_id,
        access: access.to_owned(),
        value,
    }));
    ScopedFuture {
        scope,
        future: Box::pin(future),
    }
}

pub fn without_scope<F: Future>(future: F) -> impl Future<Output = F::Output> {
    ScopedFuture {
        scope: None,
        future: Box::pin(future),
    }
}

pub fn active_handle<T: Clone + 'static>(primary_id: usize, access: &str) -> Option<T> {
    ACTIVE_SCOPE.with(|cell| {
        let borrowed = cell.borrow();
        let scope = borrowed.as_ref()?;
        (scope.primary_id == primary_id && scope.access == access)
            .then(|| scope.value.downcast_ref::<T>().cloned())
            .flatten()
    })
}
