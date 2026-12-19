//! The routed wake listener: one connection that listens on the job ready channel
//! and keeps the kinds of this worker's lanes until the worker takes them. Bursts
//! fold into one set of kinds, so a worker wakes once for many commits.

use checklist_store_admission::queues::JOB_READY_CHANNEL;
use sqlx::{PgPool, postgres::PgListener};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{sync::Notify, task::JoinHandle};

const RECONNECT: Duration = Duration::from_secs(1);

/// Wakes received since the worker last took them.
#[derive(Debug, Default)]
pub(super) struct Wakes {
    /// Kinds of this worker with a committed ready job.
    pub(super) kinds: BTreeSet<String>,
    /// The listener (re)subscribed: earlier notifications may be lost.
    pub(super) sweep: bool,
    /// Whether the listener is subscribed now.
    pub(super) subscribed: bool,
}

#[derive(Default)]
struct Shared {
    pending: Mutex<Wakes>,
    notify: Notify,
}

impl Shared {
    fn pending(&self) -> std::sync::MutexGuard<'_, Wakes> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut Wakes)) {
        change(&mut self.pending());
        self.notify.notify_one();
    }
}

pub(super) struct JobWakes {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl JobWakes {
    /// Listen on a dedicated connection of `pool` for the given job kinds.
    pub(super) fn spawn(pool: PgPool, kinds: BTreeSet<&'static str>) -> Self {
        let shared = Arc::new(Shared::default());
        let task = tokio::spawn(listen(pool, kinds, shared.clone()));
        Self { shared, task }
    }

    /// Resolves when a wake arrived that the worker has not taken yet.
    pub(super) async fn notified(&self) {
        self.shared.notify.notified().await;
    }

    pub(super) fn take(&self) -> Wakes {
        let mut pending = self.shared.pending();
        Wakes {
            kinds: std::mem::take(&mut pending.kinds),
            sweep: std::mem::take(&mut pending.sweep),
            subscribed: pending.subscribed,
        }
    }
}

impl Drop for JobWakes {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn listen(pool: PgPool, kinds: BTreeSet<&'static str>, shared: Arc<Shared>) {
    loop {
        serve_connection(&pool, &kinds, &shared).await;
        if shared.pending().subscribed {
            shared.update(|wakes| wakes.subscribed = false);
        }
        tokio::time::sleep(RECONNECT).await;
    }
}

/// Listen on one connection until it fails for good.
async fn serve_connection(pool: &PgPool, kinds: &BTreeSet<&'static str>, shared: &Shared) {
    let Ok(mut listener) = PgListener::connect_with(pool).await else {
        return;
    };
    if listener.listen(JOB_READY_CHANNEL).await.is_err() {
        return;
    }
    shared.update(subscribed);
    while let Ok(next) = listener.try_recv().await {
        receive(shared, kinds, next.as_ref().map(|n| n.payload()));
    }
}

/// Subscribed (again): anything committed before may have been missed.
fn subscribed(wakes: &mut Wakes) {
    wakes.subscribed = true;
    wakes.sweep = true;
}

/// `None` means the connection dropped and came back: notifications in between are lost.
fn receive(shared: &Shared, kinds: &BTreeSet<&'static str>, payload: Option<&str>) {
    match payload {
        Some(kind) if kinds.contains(kind) => shared.update(|wakes| {
            wakes.kinds.insert(kind.to_owned());
        }),
        Some(_) => (),
        None => shared.update(|wakes| wakes.sweep = true),
    }
}
