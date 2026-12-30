//! Native-only operations use the same view, sequence and readiness checks as
//! ordinary bridge requests. The web adapter never handles machine credentials.
mod pairing;
mod reference;
mod selection;
pub(crate) use reference::valid_id;
mod transaction;

use crate::{
    auth::Session,
    platform::{self, peer},
};
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::{BridgeCapabilities, DesktopScope};
use serde::Deserialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use uuid::Uuid;

pub fn pairing_available() -> bool {
    pairing::verified().is_ok()
}

pub fn advertise(caps: &mut BridgeCapabilities, files: bool, pairing: bool, provider: bool) {
    caps.capabilities.push("capture_clipboard".into());
    let mut add = |name: &str| {
        caps.capabilities.push(name.into());
        caps.requests.push(name.into());
    };
    if provider {
        add("open_provider");
    }
    if pairing {
        add("machine_pairing");
    }
    if files {
        add("attachment_reference_save");
        caps.capabilities.push("capture_reference".into());
    }
}

// BridgeOperation is a closed shared protocol. Translate just the three native
// envelopes, preserving the original headers for DesktopBridge to authenticate.
pub fn envelope(raw: &str) -> Result<Cow<'_, str>> {
    if raw.len() > 16_384 {
        return Ok(Cow::Borrowed(raw));
    }
    let mut value: Value = checklist_wire::json_input::decode_unique(raw.as_bytes())?;
    let op = match value["operation"].as_str() {
        Some(name @ ("machine_pairing" | "attachment_reference_save" | "open_provider")) => {
            name.to_owned()
        }
        Some(name) if crate::media::is_native_operation(name) => name.to_owned(),
        _ => return Ok(Cow::Borrowed(raw)),
    };
    let fields = value.as_object_mut().context("invalid envelope")?;
    fields.remove("operation");
    let mut message = json!({"operation":"place"});
    for key in ["view", "number", "version"] {
        message[key] = fields.remove(key).context("missing header")?;
    }
    message["place"] = json!(format!("native:{op}:{value}"));
    Ok(Cow::Owned(message.to_string()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    id: String,
}

pub struct Clipboard {
    id: Uuid,
    text: String,
}

impl Clipboard {
    pub fn read() -> Result<Self> {
        let text = arboard::Clipboard::new()?.get_text()?;
        Self::new(text)
    }
    fn new(text: String) -> Result<Self> {
        ensure!(
            !text.trim().is_empty() && text.len() <= 65536 && !text.contains('\0'),
            "invalid clipboard text"
        );
        ensure!(
            !text.split_whitespace().any(|s| {
                let s = s.trim_start_matches(['"', '\'', '(', '[', '`']);

                s.starts_with('/')
                    || s.starts_with("\\\\")
                    || s.starts_with("~/")
                    || s.to_ascii_lowercase().starts_with("file:")
                    || s.as_bytes()
                        .get(1..3)
                        .is_some_and(|v| v == b":\\" || v == b":/")
            }),
            "clipboard contains a file path"
        );
        crate::runtime::check_public(&json!(text))?;
        Ok(Self {
            id: Uuid::new_v4(),
            text,
        })
    }
    pub fn id(&self) -> String {
        self.id.to_string()
    }

    fn take(slot: &mut Option<Self>, fields: &str) -> Result<Value> {
        let Import { id } = checklist_wire::json_input::decode_unique(fields.as_bytes())?;
        ensure!(
            slot.as_ref().is_some_and(|c| c.id() == id),
            "unknown import"
        );
        Ok(json!({"id":id,"text":slot.take().context("expired import")?.text}))
    }
}

pub async fn check_retry(session: &Session, intent: &crate::journal::Intent) -> Result<()> {
    let project = intent.project.as_deref().context("missing project")?;
    let local = serde_json::from_value(intent.args["file"]["local_ref"].clone())?;
    let selection = selection::Selection::reload(session, project, local).await?;
    ensure!(
        selection.binding["revision"] == intent.args["workspace_revision"],
        "workspace changed"
    );
    Ok(())
}

pub enum Request {
    Response(Value),
    Work(Box<Work>),
}

pub enum Work {
    Reference(reference::Action),
    Pairing(pairing::Proposal),
    MediaIntake(crate::media::intake::IntakeJob),
    VerifyStill(crate::media::verify::VerifyStillJob),
}

impl Work {
    pub async fn run(self, session: &Session) -> Result<Value> {
        match self {
            Self::Reference(action) => action.run(session).await,
            Self::Pairing(proposal) => proposal.verify(session).await,
            Self::MediaIntake(job) => job.run(session).await,
            Self::VerifyStill(job) => job.run(session).await,
        }
    }
}

pub fn prepare(
    value: &str,
    scope: &DesktopScope,
    slot: &mut Option<Clipboard>,
    direct: bool,
) -> Result<Option<Request>> {
    let (name, raw) = value.split_once(':').unwrap_or_default();
    let request = match name {
        "capture_clipboard" => Request::Response(Clipboard::take(slot, raw)?),
        "capture_reference" => reference::prepare(raw, scope, false)?,
        "native" if direct => native(raw, scope)?,
        "native" => anyhow::bail!("invalid capability"),
        _ => return Ok(None),
    };
    Ok(Some(request))
}

fn native(value: &str, scope: &DesktopScope) -> Result<Request> {
    let (name, raw) = value.split_once(':').context("missing capability")?;
    match name {
        "attachment_reference_save" => reference::prepare(raw, scope, true),
        "machine_pairing" => {
            ensure!(raw == "{}", "pairing takes no arguments");
            let proposal = pairing::Proposal::choose(scope)?;
            Ok(Request::Work(Box::new(Work::Pairing(proposal))))
        }
        "open_provider" => {
            let provider: Provider = serde_json::from_str(raw)?;
            let opened = platform::owner::open(provider.provider);
            Ok(Request::Response(json!({"opened":opened})))
        }
        "media_intake_files" => {
            crate::media::intake::prepare(raw, scope, platform::owner::picker_available())
        }
        _ => anyhow::bail!("unknown native operation"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provider {
    provider: App,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum App {
    Codex,
    Claude,
    Gemini,
}

impl App {
    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::Gemini => "Antigravity",
        }
    }
}

#[cfg(test)]
mod tests;
