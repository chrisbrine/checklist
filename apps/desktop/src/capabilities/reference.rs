use super::{
    Request, Work, peer,
    selection::{self, Selection},
    transaction,
};
use crate::{auth::Session, platform::owner};
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::DesktopScope;
use checklist_wire::json_input::decode_unique;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Capture {
    Pick {
        project_id: String,
    },
    Attach {
        project_id: String,
        task_id: String,
        reference: Uuid,
        command_id: Uuid,
        expected_revision: u64,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    request_id: String,
    expected_revision: u64,
    form_revision: u64,
    file_request_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Save {
    pub project_id: String,
    pub task_id: String,
    pub kind: String,
    pub request: Field,
    pub attachment_id: Option<String>,
    pub expected_revision: Option<u64>,
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn revision(n: u64) -> bool {
    (1..=9_007_199_254_740_991).contains(&n)
}

impl Save {
    async fn target(self, session: &Session, item: &Selection) -> Result<transaction::Target> {
        let retry = crate::journal::native::pending_request(
            &session.state,
            &self.project_id,
            &self.task_id,
            &serde_json::json!(self.request),
        )?;
        let (id, local, revision) = if let Some((id, args)) = retry {
            let local = serde_json::from_value(args["file"]["local_ref"].clone())?;
            let prior: Selection = session
                .state
                .load(&selection::key(local))?
                .context("missing reference")?;
            ensure!(prior == *item, "reconcile the pending reference first");
            (
                id,
                local,
                args["expected_ticket_revision"]
                    .as_u64()
                    .context("no ticket revision")?,
            )
        } else {
            let revision = ticket_revision(session, &self.project_id, &self.task_id).await?;
            let local = Uuid::new_v4();
            session.state.store(&selection::key(local), item)?;
            (Uuid::new_v4(), local, revision)
        };
        Ok(transaction::Target {
            project: self.project_id.clone(),
            task: self.task_id.clone(),
            local,
            id,
            revision,
            save: Some(self),
        })
    }

    fn validate(&self) -> Result<()> {
        let field = &self.request;
        ensure!(
            [
                &self.project_id,
                &self.task_id,
                &field.request_id,
                &field.file_request_id
            ]
            .into_iter()
            .all(|s| valid_id(s)),
            "invalid selection"
        );
        ensure!(
            revision(field.expected_revision) && revision(field.form_revision),
            "invalid request revision"
        );
        ensure!(
            matches!(self.kind.as_str(), "either" | "file" | "directory"),
            "invalid item type"
        );
        match (&self.attachment_id, self.expected_revision) {
            (Some(id), Some(n)) if valid_id(id) && revision(n) && revision(n + 1) => Ok(()),
            (None, None) => Ok(()),
            _ => anyhow::bail!("incomplete relink"),
        }
    }
}

pub enum Action {
    Pick(String, PathBuf),
    Attach(transaction::Target),
    Save(Save, PathBuf),
}

fn allowed(scope: &DesktopScope, p: &str) -> Result<()> {
    ensure!(
        valid_id(p) && scope.allows_project(Some(p)),
        "unauthorized project"
    );
    ensure!(peer::Channel::Files.available(), "no machine host");
    Ok(())
}

fn pick_save(raw: &str, scope: &DesktopScope) -> Result<Request> {
    let mut save: Save = decode_unique(raw.as_bytes())?;
    save.validate()?;
    allowed(scope, &save.project_id)?;
    let Some((path, kind)) = owner::pick(&save.kind) else {
        return Ok(Request::Response(json!({"cancelled":true})));
    };
    save.kind = kind;
    Ok(Request::Work(Box::new(Work::Reference(Action::Save(
        save, path,
    )))))
}

pub fn prepare(raw: &str, scope: &DesktopScope, save: bool) -> Result<Request> {
    let cancelled = || Ok(Request::Response(json!({"cancelled":true})));
    if save {
        return pick_save(raw, scope);
    }
    let action = match decode_unique(raw.as_bytes())? {
        Capture::Pick { project_id } => {
            allowed(scope, &project_id)?;
            let Some((path, _)) = owner::pick("file") else {
                return cancelled();
            };
            Action::Pick(project_id, path)
        }
        Capture::Attach {
            project_id,
            task_id,
            reference,
            command_id,
            expected_revision,
        } => {
            allowed(scope, &project_id)?;
            ensure!(
                valid_id(&task_id)
                    && revision(expected_revision)
                    && !reference.is_nil()
                    && !command_id.is_nil(),
                "invalid target"
            );
            Action::Attach(transaction::Target {
                project: project_id,
                task: task_id,
                local: reference,
                id: command_id,
                revision: expected_revision,
                save: None,
            })
        }
    };
    Ok(Request::Work(Box::new(Work::Reference(action))))
}

impl Action {
    pub(super) async fn run(self, session: &Session) -> Result<Value> {
        match self {
            Self::Pick(project, path) => Selection::load(session, &project, path, "file")
                .await?
                .remember(&session.state),
            Self::Attach(target) => {
                let item = Selection::reload(session, &target.project, target.local).await?;
                ensure!(item.kind == "file", "wrong reference kind");
                target.submit(session, &item).await
            }
            Self::Save(save, path) => {
                let item = Selection::load(session, &save.project_id, path, &save.kind).await?;
                let target = save.target(session, &item).await?;
                target.submit(session, &item).await
            }
        }
    }
}

pub(super) async fn ticket_revision(session: &Session, project: &str, task: &str) -> Result<u64> {
    let data = selection::read(session, project, &format!("tickets/{task}")).await?;
    ensure!(
        data["project_id"] == project && data["id"] == task && data["trashed"] != true,
        "wrong ticket"
    );
    data["revision"]
        .as_u64()
        .or_else(|| data["revision"].as_str()?.parse().ok())
        .filter(|n| revision(*n))
        .context("invalid ticket revision")
}
