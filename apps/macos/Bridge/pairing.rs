use super::{BAD, Binding, Identity, Owner, Scope, call};
use crate::auth::{Pair, Service, Session, Tokens};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_desktop_core::{DesktopResult, DesktopTransport, OwnerKeyStore, RefreshCredentials};
use checklist_domain::identity::{Digest, Envelope, PublicKey, Signature, encode_secret};
use serde_json::json;
use std::sync::Arc;
use zeroize::Zeroizing;

pub(super) struct Pending(pub PublicKey);

impl OwnerKeyStore for Pending {
    fn public_key(&self) -> DesktopResult<PublicKey> {
        Ok(self.0)
    }
    fn public_key_fingerprint(&self) -> DesktopResult<Digest> {
        Ok(self.0.fingerprint())
    }
    fn sign_envelope(&self, e: &Envelope) -> DesktopResult<Signature> {
        if e.purpose != "owner_pair"
            || e.method != "POST /v1/auth/owner/pair/finish"
            || e.project_id.is_some()
        {
            return Err(BAD);
        }
        let raw = call(10, &e.message().map_err(|_| BAD)?)?;
        let sig = Signature::parse(&encode_secret(&raw)).map_err(|_| BAD)?;
        self.0.verify(e, &sig).map_err(|_| BAD)?;
        Ok(sig)
    }
    fn load_refresh_credentials(&self, _: &str) -> DesktopResult<Option<RefreshCredentials>> {
        Err(BAD)
    }
    fn store_refresh_credentials(&self, _: RefreshCredentials) -> DesktopResult<()> {
        Err(BAD)
    }
    fn clear_refresh_credentials(&self, _: &str) -> DesktopResult<()> {
        Err(BAD)
    }
}

pub(in crate::auth) fn ask(service: &Service) -> Result<Pair> {
    #[derive(serde::Deserialize)]
    struct Fields {
        approval: uuid::Uuid,
        code: String,
    }
    let data = call(9, service.server_id.to_string().as_bytes())?;
    let fields: Fields = serde_json::from_slice(&data)?;
    Ok(Pair {
        server_id: service.server_id,
        approval: fields.approval,
        code: Zeroizing::new(fields.code),
    })
}

pub(in crate::auth) fn finish(
    session: &mut Session,
    service: &Service,
    tokens: &Tokens,
) -> Result<()> {
    let origin = session.transport.origin().to_string();
    let scope = Scope {
        origin: origin.clone(),
        server: service.server_id,
        incarnation: service.incarnation,
        authority_epoch: service
            .authority_epoch
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| service.authority_epoch.to_string()),
        issuer: tokens.issuer_id.clone(),
        issuer_generation: tokens.issuer_generation.clone(),
    };
    let public = session.transport.key_store().public_key()?;
    RefreshCredentials::new(&origin, &scope.issuer, &tokens.refresh_token)?;
    let body = Zeroizing::new(serde_json::to_vec(
        &json!({"scope":scope,"refresh":tokens.refresh_token,"publicKey":STANDARD.encode(public.as_bytes())}),
    )?);
    call(11, &body)?;
    let owner = Owner::open(&origin)?;
    ensure!(owner.public.as_bytes() == public.as_bytes(), BAD);
    let key = call(6, public.fingerprint().as_bytes())?;
    Arc::get_mut(&mut session.state)
        .ok_or(BAD)?
        .activate(&key)?;
    session.transport = DesktopTransport::new(
        session.state.config(),
        &crate::auth::trust(&session.roots),
        Arc::new(owner),
        None,
    )?;
    session.provisioning = false;
    Ok(())
}

pub(crate) fn migrate(state: &crate::state::State, fixture: bool) -> Result<()> {
    use crate::journal::legacy_mac::migrate;
    let original = fixture.then(|| call(12, &[])).transpose()?;
    migrate(state, || Ok(call(7, &[])?.to_vec()))?;
    if let Some(original) = original {
        ensure!(call(7, &[])?.as_slice() == original.as_slice(), BAD);
        migrate(state, || anyhow::bail!("duplicate migration"))?;
        let commands = state.load::<serde_json::Value>("commands")?.ok_or(BAD)?;
        let drafts = state.load::<serde_json::Value>("drafts")?.ok_or(BAD)?;
        ensure!(
            commands.as_object().is_some_and(|rows| rows.len() == 1),
            BAD
        );
        ensure!(drafts.as_object().is_some_and(|rows| rows.len() == 4), BAD);
        println!(
            "Swift journal imported once, pending command and capture retained, source unchanged"
        );
    }
    Ok(())
}

// Only fill the missing binding after matching the installation returned over
// trusted HTTPS to the Swift pin. Never trust a page-provided server or issuer.
pub(in crate::auth) fn resume(session: &mut Session, service: &Service) -> Result<()> {
    if session.roots.is_some() {
        return Ok(());
    }
    let record: Identity = serde_json::from_slice(&call(1, &[])?)?;
    let pin = record.scope;
    let epoch = service
        .authority_epoch
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| service.authority_epoch.to_string());
    ensure!(
        pin.server == service.server_id
            && pin.incarnation == service.incarnation
            && pin.authority_epoch == epoch
            && pin.origin == session.transport.origin(),
        crate::recovery::Issue::Identity
    );
    ensure!(
        session.transport.key_store().public_key()?.as_bytes()
            == STANDARD.decode(record.public)?.as_slice(),
        BAD
    );
    if let Some(binding) = &session.binding {
        ensure!(
            binding.issuer == pin.issuer && binding.generation == pin.issuer_generation,
            BAD
        );
    } else {
        session.binding = Some(Binding {
            service: Service {
                server_id: service.server_id,
                incarnation: service.incarnation,
                authority_epoch: service.authority_epoch.clone(),
                transfer_origin: service.transfer_origin.clone(),
            },
            issuer: pin.issuer,
            generation: pin.issuer_generation,
        });
    }
    Ok(())
}

pub(crate) fn reset() -> Result<()> {
    let base = crate::state::profile(false)?.join("org.checklist.app");
    let dir = crate::platform::private::Directory::open(base)?;
    let _guard = dir.lock()?;
    call(13, &[])?;
    Ok(())
}

pub(crate) fn profile(base: std::path::PathBuf, fixture: bool) -> Result<std::path::PathBuf> {
    if fixture {
        let previous = call(8, &[])?;
        call(13, &[])?;
        ensure!(call(8, &[])?.as_slice() != previous.as_slice(), BAD);
        println!("Isolated hardware reset obtained a new Secure Enclave public key");
    }
    let bytes = call(14, &[])?;
    if bytes.is_empty() {
        return Ok(base);
    }
    let id = PublicKey::from_sec1(&bytes)?.fingerprint();
    Ok(base.join(format!("recovered-{id}")))
}

fn check_replacement(service: &Service) -> Result<()> {
    let pin = call(15, &[])?;
    if pin.is_empty() {
        return Ok(());
    }
    let value: serde_json::Value = serde_json::from_slice(&pin)?;
    let epoch = service
        .authority_epoch
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| service.authority_epoch.to_string());
    ensure!(
        value["serverID"] == service.server_id.to_string()
            && value["incarnation"] == service.incarnation.to_string()
            && value["authorityEpoch"] == epoch,
        crate::recovery::Issue::Identity
    );
    Ok(())
}

pub(in crate::auth) fn select(
    session: &mut Session,
    service: &Service,
    pair: Option<Pair>,
) -> Result<Option<Pair>> {
    if !session.provisioning {
        resume(session, service)?;
        return Ok(pair);
    }
    check_replacement(service)?;
    pair.map_or_else(|| ask(service).map(Some), |pair| Ok(Some(pair)))
}
