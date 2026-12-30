// One non-clonable sender per view. Closing it fences both unread messages and
// a dequeued job waiting for the shared transport. Never abort a dispatched send.
use super::{Job, Session, Shared};
use anyhow::Result;
use tokio::sync::{MutexGuard, mpsc};

pub struct Queue(Option<mpsc::Sender<(u64, Job)>>);

impl Queue {
    pub(super) fn open() -> (Self, mpsc::Receiver<(u64, Job)>) {
        let (tx, rx) = mpsc::channel(32);
        (Self(Some(tx)), rx)
    }

    pub fn close(&mut self) {
        self.0.take();
    }

    pub fn try_send(&self, job: (u64, Job)) -> Result<(), ()> {
        self.0.as_ref().ok_or(())?.try_send(job).map_err(|_| ())
    }
}

pub(super) async fn dispatch<'a, T>(
    shared: &'a Shared,
    rx: &mpsc::Receiver<T>,
) -> Option<Result<MutexGuard<'a, Session>>> {
    if rx.is_closed() {
        return None;
    }
    let session = shared.access().await;
    (!rx.is_closed()).then_some(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth, journal::Intent, smoke, tests::storage};
    use serde_json::{Value, json};
    use std::sync::{Arc, atomic::Ordering};
    use uuid::Uuid;

    async fn fixture() -> (Shared, smoke::Fixture) {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mock = smoke::launch(None).await.unwrap();
        let (state, keys) = storage::create(storage::profile(), &mock.origin);
        let mut session =
            auth::Session::new(state, Arc::new(keys), Some(mock.roots.clone())).unwrap();
        session
            .connect(Some(auth::Pair {
                server_id: mock.pair.server_id,
                approval: mock.pair.approval,
                code: mock.pair.code.clone(),
            }))
            .await
            .unwrap();
        (Shared::new(session), mock)
    }

    async fn send(shared: &Shared, rx: &mut mpsc::Receiver<Uuid>) -> Result<()> {
        while let Some(id) = rx.recv().await {
            let Some(session) = dispatch(shared, rx).await else {
                break;
            };
            let intent = Intent {
                route: "task_create".into(),
                project: Some(smoke::PROJECT.into()),
                args: json!({"title":"Queued"}),
            };
            let session = session?;
            super::super::write(&session, intent, id).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn closing_waiting_view_discards_dequeued_and_buffered_writes() {
        let (shared, mock) = fixture().await;
        let transfer = shared.access().await.unwrap();
        let (tx, mut rx) = mpsc::channel(2);
        for _ in 0..2 {
            tx.try_send(Uuid::new_v4()).unwrap();
        }
        let mut worker = std::pin::pin!(send(&shared, &mut rx));
        tokio::select! {biased; _=&mut worker=>panic!("transfer lock bypassed"), _=std::future::ready(())=>{}}
        assert_eq!(tx.capacity(), 1);
        drop(tx);
        drop(transfer);
        worker.await.unwrap();
        assert_eq!(mock.admissions.load(Ordering::Acquire), 0);
        assert!(!mock.verified.load(Ordering::Acquire));
        assert!(
            shared
                .access()
                .await
                .unwrap()
                .state
                .load::<Value>("commands")
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn closing_after_dispatch_finishes_receipt_and_suppresses_replay() {
        let (shared, mock) = fixture().await;
        let (tx, mut rx) = mpsc::channel(2);
        let id = Uuid::new_v4();
        tx.try_send(id).unwrap();
        let mut worker = std::pin::pin!(send(&shared, &mut rx));
        tokio::select! {biased; _=&mut worker=>panic!("expected in-flight request"), _=std::future::ready(())=>{}}
        assert!(shared.session.try_lock().is_err());
        drop(tx);
        worker.await.unwrap();
        let stored = shared
            .access()
            .await
            .unwrap()
            .state
            .load::<Value>("commands")
            .unwrap()
            .unwrap();
        assert!(stored[id.to_string()]["receipt"].is_object());
        assert!(mock.verified.swap(false, Ordering::AcqRel));
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(id).unwrap();
        let guard = dispatch(&shared, &rx).await.unwrap().unwrap();
        let intent = Intent {
            route: "task_create".into(),
            project: Some(smoke::PROJECT.into()),
            args: json!({"title":"Queued"}),
        };
        intent
            .submit(&guard, rx.recv().await.unwrap())
            .await
            .unwrap();
        assert!(!mock.verified.load(Ordering::Acquire));
        assert_eq!(mock.admissions.load(Ordering::Acquire), 1);
    }
}
