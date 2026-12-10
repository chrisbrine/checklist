use super::{ProviderKind, Sessions, stager};
use crate::machine::MachineStore;
use checklist_cli_container_relay::{Provider, Registration, Serving, SessionKey};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::{BrokerBinding, Machine, mcp::channel::SharedEnrollment};
use serde_json::Value;
use std::{io, sync::Arc};
use uuid::Uuid;

/// Active conversation session on one admitted channel. Returns its verified
/// enrollment to `MachineStore::sessions` on normal drop unless revoked.
pub(super) struct ActiveSession {
    conversation: Uuid,
    machine: Machine,
    session: Option<SharedEnrollment>,
    _registration: Option<Registration>,
    store: Arc<MachineStore>,
    key: SessionKey,
    revoked: bool,
}

impl ActiveSession {
    pub(super) fn revoke(&mut self) {
        self.revoked = true;
        self.session = None;
        self._registration = None;
    }

    pub(super) fn parts(&mut self) -> Option<(Uuid, &mut Machine, &mut SharedEnrollment)> {
        Some((self.conversation, &mut self.machine, self.session.as_mut()?))
    }
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        if !self.revoked && let Some(session) = self.session.take() {
            self.store.sessions.put(self.key.clone(), session.enrolled);
        }
    }
}

pub(super) async fn resume_or_enroll(
    ctx: &Sessions<'_>,
    machine: Machine,
    binding: &BrokerBinding,
    conversation: Uuid,
    mut verify: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
) -> Option<(ActiveSession, Vec<Value>)> {
    let key = (ctx.workspace.path.clone(), ctx.channel.provider.container_scope().to_owned(), conversation);
    let make_source = || stager(ctx.channel, ctx.workspace, ctx.store, conversation);
    let (session, schemas) =
        match try_resume(&machine, ctx.store, &key, binding, &mut verify, make_source).await {
            Some(resumed) => resumed,
            None => {
                let mut fresh = SharedEnrollment::enroll(&machine, binding, &mut verify, make_source()).await.ok()?;
                let schemas = fresh.discover(&mut verify).await?;
                (fresh, schemas)
            }
        };
    ctx.store.catalogs.remember(&ctx.workspace.path, &schemas);
    let active = ActiveSession {
        conversation, machine, _registration: register(ctx, &session),
        session: Some(session), store: Arc::clone(ctx.store), key, revoked: false,
    };
    Some((active, schemas))
}

async fn try_resume(
    machine: &Machine,
    store: &MachineStore,
    key: &SessionKey,
    binding: &BrokerBinding,
    verify: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    make_source: impl Fn() -> Option<Arc<dyn checklist_client::commands::mcp::channel::SourceCapture>>,
) -> Option<(SharedEnrollment, Vec<Value>)> {
    let mut session = SharedEnrollment::new(store.sessions.take(key, binding)?, make_source());
    session.refresh_if_due(machine, verify).await.ok()?;
    let schemas = session.discover(verify).await?;
    Some((session, schemas))
}

fn register(ctx: &Sessions<'_>, session: &SharedEnrollment) -> Option<Registration> {
    let ch = ctx.channel;
    NativeRecipient::enrolled(&session.enrolled).map(|r| {
        let provider = match ch.provider {
            ProviderKind::Claude => Provider::Claude,
            ProviderKind::Codex => Provider::Codex,
            ProviderKind::Gemini => Provider::Gemini,
        };
        let serving = Serving {
            shim_pid: ch.shim.0, provider_pid: ch.parent.0, provider_start: ch.parent.1.start,
            container_id: ch.container.id.clone(), t3_container: ch.container.name == "t3code",
            provider, generation: r.generation,
        };
        ctx.registry.register(r.session, serving)
    })
}
