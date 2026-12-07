use super::provision::Store;
use crate::desktop_providers::{Target, claude, codex};
use checklist_cli_capture::BoundWorkspace;
use checklist_cli_native_proof::desktop::{DeliveryHint, DeliveryHints, NativeRecipient};
use checklist_client::commands::{BrokerBinding, Error};
use claude::ClaudeHost;
use serde_json::json;
use std::{
    collections::{BTreeMap, btree_map::Entry},
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::broadcast,
    task::JoinHandle,
    time::Instant,
};
use uuid::Uuid;

const BUFFER: usize = 64;

pub(super) struct Hints {
    sender: broadcast::Sender<DeliveryHint>,
    active: Arc<Mutex<BTreeMap<Uuid, usize>>>,
}

impl Default for Hints {
    fn default() -> Self {
        Self {
            sender: broadcast::channel(BUFFER).0,
            active: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }
}

impl Hints {
    fn register(&self, session: Uuid) -> Option<(Registration, broadcast::Receiver<DeliveryHint>)> {
        *self.active.lock().ok()?.entry(session).or_default() += 1;
        Some((
            Registration {
                session,
                active: self.active.clone(),
            },
            self.sender.subscribe(),
        ))
    }

    fn is_live(&self, session: Uuid) -> Option<bool> {
        Some(self.active.lock().ok()?.contains_key(&session))
    }
}

struct Registration {
    session: Uuid,
    active: Arc<Mutex<BTreeMap<Uuid, usize>>>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let Ok(mut active) = self.active.lock() else {
            return;
        };
        let Entry::Occupied(mut entry) = active.entry(self.session) else {
            return;
        };
        *entry.get_mut() -= 1;
        if *entry.get() == 0 {
            entry.remove();
        }
    }
}

pub(super) struct Worker(JoinHandle<()>);

impl Worker {
    pub(super) fn spawn(future: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(tokio::spawn(future))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) fn start(store: Arc<Store>) -> Worker {
    Worker::spawn(async move {
        if let Err(error) = consume(&store).await {
            eprintln!("Checklist Mac wake stream unavailable: {error}");
        }
    })
}

async fn consume(store: &Store) -> io::Result<()> {
    let mut checkpoint = None;
    let mut retried = false;
    loop {
        let started = Instant::now();
        let machine = store.wake_machine().await?;
        let outcome = receive(&machine, store, &mut checkpoint).await;
        if let Err(error @ (Error::Protocol(_) | Error::Invalid(_))) = outcome {
            return Err(io::Error::other(error));
        }
        if outcome
            .as_ref()
            .err()
            .is_some_and(|error| matches!(error, Error::Http(status) if status.as_u16() == 409))
        {
            checkpoint = None;
        }
        if started.elapsed() >= Duration::from_secs(20) {
            retried = false;
        }
        if retried {
            return Err(io::Error::other(
                "delivery hint stream closed twice before establishing",
            ));
        }
        // Transport reconnect resumes the same generation's encrypted cursor.
        // No provider work starts without a scoped post-commit delivery hint.
        retried = true;
    }
}

async fn receive(
    machine: &checklist_client::commands::Machine,
    store: &Store,
    checkpoint: &mut Option<String>,
) -> Result<(), Error> {
    let mut stream = DeliveryHints::connect(machine, checkpoint.as_deref()).await?;
    while let Some(frame) = stream.next().await? {
        if let Some(hint) = frame.hint {
            publish(store, machine, hint).await?;
        }
        *checkpoint = Some(frame.checkpoint);
    }
    Ok(())
}

async fn publish(
    store: &Store,
    machine: &checklist_client::commands::Machine,
    hint: DeliveryHint,
) -> Result<(), Error> {
    match store.hints.is_live(hint.recipient_session_id) {
        Some(true) => {
            let _ = store.hints.sender.send(hint);
        }
        Some(false) => match machine.inactive_delivery_hint(&json!(hint)).await {
            Err(Error::Http(status)) if status.as_u16() == 403 => {}
            result => result?,
        },
        None => return Err(Error::Protocol("Mac wake registrations unavailable")),
    }
    Ok(())
}

pub(super) async fn next_for(
    stream: &mut broadcast::Receiver<DeliveryHint>,
    recipient: NativeRecipient,
) -> Option<DeliveryHint> {
    loop {
        match stream.recv().await {
            Ok(hint) if hint.recipient_session_id == recipient.session => return Some(hint),
            Err(broadcast::error::RecvError::Closed) => return None,
            _ => {}
        }
    }
}

pub(super) fn codex(
    store: Arc<Store>,
    proof: codex::macos::AppProof,
    workspace: PathBuf,
    binding: BrokerBinding,
    recipient: NativeRecipient,
) -> Option<Worker> {
    let target = store.wake_target(&binding, recipient)?;
    let root = BoundWorkspace::from_observed_root(&workspace, &binding).ok()?;
    let account = proof.account();
    let thread = target.conversation;
    let checked_store = store.clone();
    let checked_workspace = workspace.clone();
    let authority = move || {
        root.verify().is_ok()
            && checked_store
                .codex_grant(account, &checked_workspace, thread)
                .is_ok_and(|current| current == binding)
    };
    Some(Worker::spawn(async move {
        let Some(mut host) =
            codex::macos::RegisteredHost::bind_app(target.clone(), proof, workspace, authority)
        else {
            return;
        };
        let Some((_registration, mut stream)) = store.hints.register(recipient.session) else {
            return;
        };
        let Ok(machine) = store.wake_machine().await else {
            return;
        };
        if machine
            .lease(json!({"target":target.wire(),"lease":{"action":"activate"}}))
            .await
            .is_err()
        {
            return;
        }
        let _ = run_codex(&store, recipient, &mut stream, &target, &mut host).await;
    }))
}

async fn run_codex(
    store: &Store,
    recipient: NativeRecipient,
    stream: &mut broadcast::Receiver<DeliveryHint>,
    target: &Target,
    host: &mut codex::macos::RegisteredHost,
) -> Option<()> {
    while let Some(hint) = next_for(stream, recipient).await {
        let machine = store.wake_machine().await.ok()?;
        if host.loaded_for_wake() {
            let _ = codex::dispatch_hint(&machine, target, host, Some(hint.message_id)).await;
        } else {
            let _ = machine.inactive_delivery_hint(&json!(hint)).await;
        }
    }
    Some(())
}

enum ClaudeWake {
    Hint(DeliveryHint),
    Callback(UnixStream),
}

async fn claude_wake(
    listener: &UnixListener,
    stream: &mut broadcast::Receiver<DeliveryHint>,
    recipient: NativeRecipient,
) -> Option<ClaudeWake> {
    crate::machine_host::mac_channel::first_ready(
        async {
            listener
                .accept()
                .await
                .ok()
                .map(|(socket, _)| ClaudeWake::Callback(socket))
        },
        async { next_for(stream, recipient).await.map(ClaudeWake::Hint) },
    )
    .await
}

pub(super) fn claude(
    store: Arc<Store>,
    binding: BrokerBinding,
    recipient: NativeRecipient,
    launch: super::provider::VerifiedLaunch,
    shim: super::launch::ObservedShim,
    listener: io::Result<UnixListener>,
) -> Worker {
    Worker::spawn(async move {
        let (Some(target), Some(app), Ok(listener)) = (
            store.wake_target(&binding, recipient),
            &launch.app,
            listener,
        ) else {
            return;
        };
        let checked = (store.clone(), binding.clone(), launch.clone(), shim.clone());
        let authority = move || claude_current(&checked.0, &checked.1, &checked.2, &checked.3);
        let Some(host) =
            claude::macos::RegisteredHost::bind_app(target.clone(), app, &listener, authority)
        else {
            return;
        };

        let Some((_registration, mut stream)) = store.hints.register(recipient.session) else {
            return;
        };
        let _ = run_claude(&store, recipient, &listener, &mut stream, &target, &host).await;
    })
}

async fn run_claude(
    store: &Store,
    recipient: NativeRecipient,
    listener: &UnixListener,
    stream: &mut broadcast::Receiver<DeliveryHint>,
    target: &Target,
    host: &claude::macos::RegisteredHost,
) -> Option<()> {
    let receipts = claude::Receipts::default();
    while let Some(event) = claude_wake(listener, stream, recipient).await {
        handle_claude_wake(store, event, target, host, &receipts).await?;
    }
    Some(())
}

async fn handle_claude_wake(
    store: &Store,
    event: ClaudeWake,
    target: &Target,
    host: &claude::macos::RegisteredHost,
    receipts: &claude::Receipts,
) -> Option<()> {
    let machine = store.wake_machine().await.ok()?;
    match event {
        ClaudeWake::Hint(hint) if host.endpoint(target).is_none() => {
            let _ = machine.inactive_delivery_hint(&json!(hint)).await;
            return None;
        }
        ClaudeWake::Hint(hint) => {
            let _ = claude::dispatch_hint(&machine, target, host, receipts, Some(hint.message_id))
                .await;
        }
        ClaudeWake::Callback(socket) => {
            let _ = claude::macos::receive(&machine, host, receipts, socket).await;
        }
    }
    Some(())
}

fn claude_current(
    store: &Store,
    binding: &BrokerBinding,
    launch: &super::provider::VerifiedLaunch,
    shim: &super::launch::ObservedShim,
) -> bool {
    let process = &shim.process;
    let current = claude::macos::ClaudeLaunch::observe(
        process.pid,
        (process.uid, process.gid),
        process.started,
        &shim.audit_token,
    );
    current.is_some_and(|current| Some(&current) == launch.app.as_ref())
        && store.grant(launch).is_ok_and(|current| current == *binding)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mac_wake_matches_the_exact_recipient() {
        let hub = Hints::default();
        let recipient = NativeRecipient {
            session: Uuid::new_v4(),
            generation: 1,
        };
        let ignored = DeliveryHint {
            recipient_session_id: Uuid::new_v4(),
            message_id: Uuid::new_v4(),
        };
        let accepted = DeliveryHint {
            recipient_session_id: recipient.session,
            message_id: Uuid::new_v4(),
        };
        let (registration, mut stream) = hub.register(recipient.session).unwrap();
        assert_eq!(hub.is_live(recipient.session), Some(true));
        hub.sender.send(ignored).unwrap();
        hub.sender.send(accepted).unwrap();
        assert_eq!(
            next_for(&mut stream, recipient).await.unwrap().message_id,
            accepted.message_id
        );
        drop(registration);
        assert_eq!(hub.is_live(recipient.session), Some(false));
    }
}
