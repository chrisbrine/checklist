//! Swift Journal payload after PrivateFileStore has checked its application,
//! root and account. No filesystem paths or credentials go to the WebView.
mod forms;
mod routes;
use super::{Intent, JOURNAL, Pending, Records, retention};
use crate::state::State;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_wire::json_input::decode_unique;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MARKER: &str = "swift-journal-v1";
type Drafts = BTreeMap<String, String>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    commands: Vec<Command>,
    drafts: Vec<Draft>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    admission: Admission,
    intent: Original,
    feature: Option<Feature>,
    settled: Option<bool>,
    #[serde(rename = "decisionReceipt")]
    decision: Option<Decision>,
}
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Decision {
    AwaitingLookup,
    Committed,
    Succeeded,
}
#[derive(Deserialize)]
struct Admission {
    command_id: String,
    command_admission: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Original {
    method: String,
    target: Target,
    arguments: String,
    route: Option<Vec<String>>,
    #[serde(rename = "pathArgumentNames")]
    paths: Vec<String>,
    #[serde(rename = "idInBody")]
    _id_in_body: bool,
    #[serde(rename = "projectIDInBody")]
    project_in_body: Option<bool>,
}
#[derive(Deserialize)]
struct Target {
    #[serde(rename = "projectID")]
    project: Option<String>,
    form: String,
}
#[derive(Deserialize)]
struct Draft {
    target: Target,
    content: String,
}
#[derive(Deserialize)]
struct Feature {
    scope: Target,
    content: Option<String>,
}

impl Target {
    fn key(&self) -> Result<String> {
        ensure!(
            (1..=512).contains(&self.form.len())
                && self.project.as_ref().is_none_or(|v| !v.is_empty()),
            "invalid draft scope"
        );
        Ok(json!(["swift", self.project, 1, self.form]).to_string())
    }
}

impl Original {
    fn validate(&self, fields: &mut serde_json::Map<String, Value>) -> Result<()> {
        for key in [
            "command_id",
            "origin",
            "actor",
            "role",
            "device_id",
            "human_origin",
            "secret_payload",
        ] {
            ensure!(!fields.contains_key(key), "invalid legacy argument");
        }
        let project = &self.target.project;
        if self.project_in_body == Some(true) || fields.contains_key("project_id") {
            ensure!(
                project.is_some()
                    && fields.get("project_id").and_then(Value::as_str) == project.as_deref(),
                "project mismatch"
            );
            if self.project_in_body == Some(true) {
                fields.remove("project_id");
            }
        }
        for key in &self.paths {
            let value = fields
                .get(key)
                .and_then(Value::as_str)
                .context("invalid path field")?;
            ensure!(
                self.route
                    .as_ref()
                    .is_some_and(|r| r.iter().any(|v| v == value)),
                "invalid path"
            );
        }
        if let Some(route) = &self.route {
            ensure!(
                route.first().is_some_and(|v| v == "v1"),
                "invalid legacy route"
            );
        }
        Ok(())
    }

    fn convert(self) -> Result<Intent> {
        self.target.key()?;
        let bytes = STANDARD.decode(&self.arguments)?;
        ensure!(
            bytes.len() <= 128 * 1024 && (1..=96).contains(&self.method.len()),
            "invalid command"
        );
        let mut args: Value = decode_unique(&bytes)?;
        let fields = args.as_object_mut().context("invalid arguments")?;
        self.validate(fields)?;
        if self.method == "message_send"
            && let Some(content @ Value::Object(_)) = fields.get_mut("content")
        {
            *content = Value::String(serde_json::to_string(content)?);
        }
        let route = self.desktop_route(&args)?;
        let project = self.target.project;
        // The original route, body flags and feature are also retained verbatim.
        let mut intent = Intent {
            route,
            project,
            args,
        };
        intent.normalize()?;
        Ok(intent)
    }
}

fn import_commands(commands: Vec<Command>, state: &State, rows: &mut Records) -> Result<()> {
    let mut ids = BTreeSet::new();
    for item in commands {
        let id = checklist_client_transport::command::canonical_id(&item.admission.command_id)?;
        ensure!(
            id.get_version_num() == 4 && ids.insert(id),
            "invalid legacy command ID"
        );
        if item.settled == Some(true)
            || matches!(
                item.decision,
                Some(Decision::Succeeded | Decision::Committed)
            )
        {
            continue;
        }
        insert(item, id, state, rows)?;
    }
    Ok(())
}

fn insert(item: Command, id: uuid::Uuid, state: &State, rows: &mut Records) -> Result<()> {
    if let Some(feature) = item.feature {
        feature.scope.key()?;
        if let Some(bytes) = feature.content {
            STANDARD.decode(bytes)?;
        }
    }
    let admission = item
        .admission
        .command_admission
        .context("missing admission")?;
    ensure!(
        (1..=512).contains(&admission.len()) && admission.bytes().all(|b| b.is_ascii_graphic()),
        "invalid admission"
    );
    let intent = item.intent.convert()?;
    if let Some(existing) = rows.get(&id) {
        ensure!(
            existing.intent == intent && existing.command == id && existing.admission == admission,
            "command collision"
        );
    } else {
        retention::check(state, id)?;
        rows.insert(
            id,
            Pending {
                command: id,
                admission,
                intent,
                receipt: None,
            },
        );
    }
    Ok(())
}

// Swift stores named captures separately. Validate each one, but only seed
// the floating form from the default draft. Preserve every original byte.
#[derive(Deserialize, serde::Serialize)]
struct Capture {
    #[serde(skip_serializing, rename = "identity")]
    _identity: uuid::Uuid,
    title: String,
    brief: String,
    project: String,
    #[serde(rename(deserialize = "epic", serialize = "epic_id"))]
    epic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(skip_serializing)]
    pending: bool,
    #[serde(skip_serializing)]
    created: Option<Value>,
}

fn import_drafts(items: Vec<Draft>, drafts: &mut Drafts) -> Result<()> {
    let mut names = BTreeSet::new();
    for draft in items {
        let key = draft.target.key()?;
        let bytes = STANDARD.decode(&draft.content)?;
        ensure!(
            names.insert(key.clone()) && drafts.get(&key).is_none_or(|v| v == &draft.content),
            "draft collision"
        );
        forms::project(&draft.target, &bytes, drafts)?;
        drafts.insert(key, draft.content);
        restore_capture(&draft.target, &bytes, drafts)?;
    }
    ensure!(drafts.len() <= 512, "draft storage full");
    Ok(())
}

// Validate the entire payload and all destination conflicts before the first
// write. Interrupted writes can be repeated. Never replay an action on import.
pub(crate) fn migrate(state: &State, read: impl FnOnce() -> Result<Vec<u8>>) -> Result<()> {
    if state.load::<bool>(MARKER)? == Some(true) {
        return Ok(());
    }
    let bytes = zeroize::Zeroizing::new(read()?);
    if !bytes.is_empty() {
        import(state, &bytes)?;
    }
    state.store(MARKER, &true)
}

fn import(state: &State, bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() <= 512 * 1024, "legacy journal too large");
    let journal: Journal = decode_unique(bytes)?;
    let mut rows = state.load::<Records>(JOURNAL)?.unwrap_or_default();
    let mut drafts = state.load::<Drafts>("drafts")?.unwrap_or_default();
    import_commands(journal.commands, state, &mut rows)?;
    import_drafts(journal.drafts, &mut drafts)?;
    state.store("swift-original", &STANDARD.encode(bytes))?;
    state.store(JOURNAL, &rows)?;
    state.store("drafts", &drafts)?;
    Ok(())
}

fn restore_capture(target: &Target, bytes: &[u8], drafts: &mut Drafts) -> Result<()> {
    if target.form == "ticket-capture" || target.form.starts_with("ticket-capture:") {
        ensure!(target.project.is_none(), "invalid capture scope");
        let capture: Capture = decode_unique(bytes)?;
        if target.form == "ticket-capture" && !capture.pending && capture.created.is_none() {
            drafts
                .entry(json!(["capture", "floating", "1", "form"]).to_string())
                .or_insert(serde_json::to_string(&capture)?);
        }
    }
    Ok(())
}
