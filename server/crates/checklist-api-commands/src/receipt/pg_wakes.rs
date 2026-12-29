use checklist_store_runtime::{
    Store,
    events::{Wake, WakeListener},
};
use sqlx::PgPool;
use std::sync::{Arc, atomic::AtomicU64};
use tokio::{sync::watch, task::JoinHandle};

pub(super) async fn spawn_wake_forwarder(
    pool: &PgPool,
    _cache_store: Arc<Store>,
) -> (JoinHandle<()>, watch::Receiver<()>, Arc<AtomicU64>) {
    let (notify, wakes_rx) = watch::channel(());
    let listener = WakeListener::connect_pool(pool).await.unwrap();
    // Mirror production `application/listen.rs`: forward `Wake::Changes` and
    // `Wake::Jobs` directly without running per-NOTIFY cache-advance queries.
    let cache_advances = Arc::new(AtomicU64::new(0));
    let task = tokio::spawn(forward_wakes(listener, notify));
    (task, wakes_rx, cache_advances)
}

async fn forward_wakes(mut listener: WakeListener, notify: watch::Sender<()>) {
    while let Ok(wake) = listener.next().await {
        handle_wake(wake, &notify);
    }
}

fn handle_wake(wake: Wake, notify: &watch::Sender<()>) {
    if matches!(wake, Wake::Changes | Wake::Jobs) {
        notify.send_replace(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_wake_notifies_without_db_queries() {
        let (notify, mut wakes_rx) = watch::channel(());
        wakes_rx.borrow_and_update();

        handle_wake(Wake::Changes, &notify);
        assert!(wakes_rx.has_changed().unwrap());

        wakes_rx.borrow_and_update();
        handle_wake(Wake::Reconnected, &notify);
        assert!(!wakes_rx.has_changed().unwrap());
    }
}
