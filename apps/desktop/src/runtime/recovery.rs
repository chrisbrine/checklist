use super::{Session, Shared};
use crate::{
    recovery::{Issue, RETRY},
    settings,
    window::Action,
};
use anyhow::{Result, ensure};
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Link {
    Online,
    Checking,
    Paused(Issue),
}

impl Link {
    pub fn online(self) -> bool {
        self == Self::Online
    }
    fn can_retry(self) -> bool {
        matches!(self,Self::Paused(issue) if issue.automatic())
    }
}

impl Shared {
    pub fn monitor(&self) {
        let shared = self.clone();
        let mut rx = shared.link.subscribe();
        tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                let state = *rx.borrow_and_update();
                match state {
                    Link::Online => settings::dispatch(Action::Connection(None)),
                    Link::Checking => shared.reconnect().await,
                    Link::Paused(issue) => {
                        settings::dispatch(Action::Connection(Some(issue)));
                        if state.can_retry() {
                            tokio::select! {
                                _=tokio::time::sleep(RETRY)=>shared.retry_if_due(state),
                                _=rx.changed()=>rx.mark_changed(),
                            }
                        }
                    }
                }
            }
        });
    }

    fn retry_if_due(&self, expected: Link) {
        self.link.send_if_modified(|state| {
            if *state != expected || !state.can_retry() {
                return false;
            }
            *state = Link::Checking;
            true
        });
    }

    // Never cancel a credential rotation or an already dispatched command.
    // A lock arriving during the probe takes precedence over its result.
    async fn reconnect(&self) {
        let mut session = self.session.lock().await;
        if *self.link.borrow() != Link::Checking {
            return;
        }
        let result = session.recheck().await;
        let status = match result {
            Ok(()) => {
                self.current.send_replace(session.transport.clone());
                Link::Online
            }
            Err(error) => Link::Paused(Issue::classify(&error)),
        };
        self.link.send_if_modified(|state| {
            if *state != Link::Checking {
                return false;
            }
            *state = status;
            true
        });
    }

    pub fn wake(&self, locked: bool) {
        self.update_link(locked, true);
    }

    // App activation retries an outage, but a healthy transport must keep its event stream.
    pub fn activate(&self, locked: bool) {
        self.update_link(locked, false);
    }

    fn update_link(&self, locked: bool, force_recheck: bool) {
        self.link.send_if_modified(|state| {
            if !locked && !force_recheck && state.online() {
                return false;
            }
            let next = if locked {
                Link::Paused(Issue::Locked)
            } else {
                Link::Checking
            };
            if *state == next {
                return false;
            }
            *state = next;
            true
        });
    }

    pub fn failed(&self, error: &anyhow::Error) {
        let issue = Issue::classify(error);
        if issue == Issue::Local {
            return;
        }
        self.interrupt(issue);
    }

    pub fn interrupt(&self, issue: Issue) {
        self.link.send_if_modified(|state| {
            if !state.online() {
                return false;
            }
            *state = Link::Paused(issue);
            true
        });
    }

    pub(super) async fn guarded(&self) -> Result<tokio::sync::MutexGuard<'_, Session>> {
        let mut session = self.session.lock().await;
        ensure!(self.link.borrow().online(), "waiting for reconnection");
        let changed = session
            .ensure_access()
            .await
            .inspect_err(|e| self.failed(e))?;
        ensure!(self.link.borrow().online(), "session paused");
        if changed {
            self.current.send_replace(session.transport.clone());
        }
        Ok(session)
    }
}

pub async fn online(rx: &mut watch::Receiver<Link>) -> bool {
    rx.wait_for(|state| state.online()).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::storage;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn activation_keeps_a_healthy_link_and_retries_a_paused_link() {
        let shared = Shared::new(storage::connected(storage::profile()).await);
        let link = shared.link.subscribe();
        shared.activate(false);
        assert!(!link.has_changed().unwrap());
        shared.interrupt(Issue::Offline);
        shared.activate(false);
        assert_eq!(*link.borrow(), Link::Checking);
        shared.activate(true);
        assert_eq!(*link.borrow(), Link::Paused(Issue::Locked));
        shared.activate(false);
        assert_eq!(*link.borrow(), Link::Checking);
        shared.reconnect().await;
        assert!(link.borrow().online());
        shared.wake(false);
        assert_eq!(*link.borrow(), Link::Checking);
    }

    #[tokio::test]
    async fn lock_interrupts_retry_and_wake_rechecks_bound_installation() {
        let session = storage::connected(storage::profile()).await;
        let state = session.state.clone();
        let draft = json!({"ticket":"pending"});
        state.store("drafts", &draft).unwrap();
        let shared = Shared::new(session);
        let mut current = shared.current.subscribe();
        shared.interrupt(Issue::Offline);
        assert!(shared.link.borrow().can_retry());
        shared.wake(false);
        shared.wake(true);
        shared.retry_if_due(Link::Paused(Issue::Offline));
        shared.reconnect().await;
        assert_eq!(*shared.link.borrow(), Link::Paused(Issue::Locked));
        assert!(shared.access().await.is_err());
        assert!(!current.has_changed().unwrap());
        shared.wake(false);
        shared.reconnect().await;
        current.changed().await.unwrap();
        assert!(shared.link.borrow().online());
        assert_eq!(current.borrow().origin(), state.config().origin());
        assert_eq!(state.load::<Value>("drafts").unwrap(), Some(draft));
    }

    #[tokio::test]
    async fn failed_reconnect_preserves_journal_until_explicit_same_command_retry() {
        use crate::{journal::Intent, smoke};
        use checklist_client_transport::command::admit;
        use std::sync::{Arc, atomic::Ordering};
        use uuid::Uuid;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mock = smoke::launch(None).await.unwrap();
        let (state, keys) = storage::create(storage::profile(), &mock.origin);
        let mut session = Session::new(state.clone(), Arc::new(keys), Some(mock.roots)).unwrap();
        session.connect(Some(mock.pair)).await.unwrap();
        let id = Uuid::new_v4();
        let admission = admit(session.authorized(session.post("/v1/command-admissions")))
            .await
            .unwrap();
        let intent = Intent {
            route: "task_create".into(),
            project: Some(smoke::PROJECT.into()),
            args: json!({"title":"queued"}),
        };
        let row = json!({id.to_string():{"intent":intent,"command":admission.command_id,"admission":admission.proof(),"receipt":null}});
        state.store("commands", &row).unwrap();
        let shared = Shared::new(session);
        let current = shared.current.subscribe();
        for (fault, issue) in [
            (1, Issue::InvalidReply),
            (1, Issue::InvalidReply),
            (2, Issue::Identity),
        ] {
            mock.service_fault.store(fault, Ordering::Release);
            shared.wake(false);
            shared.reconnect().await;
            assert_eq!(*shared.link.borrow(), Link::Paused(issue));
            assert_eq!(shared.link.borrow().can_retry(), fault == 1);
            assert!(!current.has_changed().unwrap());
            assert!(shared.access().await.is_err());
        }
        mock.service_fault.store(0, Ordering::Release);
        shared.wake(false);
        shared.reconnect().await;
        let session = shared.access().await.unwrap();
        assert!(current.has_changed().unwrap());
        assert!(!mock.verified.load(Ordering::Acquire));
        assert_eq!(state.load::<Value>("commands").unwrap().unwrap(), row);
        intent.submit(&session, id).await.unwrap();
        assert!(mock.verified.load(Ordering::Acquire));
        assert_eq!(mock.admissions.load(Ordering::Acquire), 1);
        assert!(
            state.load::<Value>("commands").unwrap().unwrap()[id.to_string()]["receipt"]
                .is_object()
        );
    }
}
