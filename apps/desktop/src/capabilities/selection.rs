use crate::{auth::Session, workspace};
use anyhow::{Context, Result, ensure};
use checklist_client_session::file_observation::{EntryKind, FileObservation};
use checklist_domain::identity::Digest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(PartialEq, Deserialize, Serialize)]
pub(super) struct Selection {
    pub project: String,
    pub path: PathBuf,
    pub binding: Value,
    pub kind: String,
    pub name: String,
    pub size: u64,
    stamp: Digest,
}

pub(super) async fn read(session: &Session, project: &str, resource: &str) -> Result<Value> {
    let selector = checklist_wire::browser_selector::encode(project).context("invalid project")?;
    let path = crate::runtime::native_path(&format!("/v1/projects/{selector}/{resource}"))?;
    let reply = session.transport.read(&path, None).await?;
    ensure!(reply.status == 200, "missing resource");
    let mut data: Value = serde_json::from_str(reply.body.as_deref().context("empty reply")?)?;
    Ok(data["data"].take())
}

pub(super) async fn settings(session: &Session, project: &str) -> Result<Value> {
    let data = read(session, project, "settings").await?;
    ensure!(
        data["id"] == project && data["archived"] != true,
        "unauthorized project"
    );
    Ok(data)
}

impl Selection {
    pub async fn load(session: &Session, project: &str, path: PathBuf, kind: &str) -> Result<Self> {
        let mut data = settings(session, project).await?;
        Self::observe(project, path, kind, data["workspace_binding"].take())
    }

    pub async fn reload(session: &Session, project: &str, local: Uuid) -> Result<Self> {
        let saved: Self = session
            .state
            .load(&key(local))?
            .context("missing reference")?;
        ensure!(saved.project == project, "wrong project");
        let current = Self::load(session, project, saved.path.clone(), &saved.kind).await?;
        ensure!(saved == current, "reference changed");
        Ok(saved)
    }

    pub fn observe(project: &str, path: PathBuf, kind: &str, binding: Value) -> Result<Self> {
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .context("missing filename")?
            .to_owned();
        ensure!(
            !name.trim().is_empty()
                && name.len() <= 200
                && !name.contains(['/', '\\'])
                && !name.contains(char::is_control),
            "invalid label"
        );
        crate::runtime::check_public(&json!(name))?;
        let target = observe(&path, kind)?;
        ensure!(
            path.ancestors().skip(1).any(|parent| {
                let Ok(root) = workspace::open(parent) else {
                    return false;
                };
                workspace::check(&root, &binding).is_ok()
            }),
            "selection outside the verified workspace"
        );
        let stamp = Digest::canonical(&(
            target.device.to_string(),
            target.inode.to_string(),
            target.mode,
            target.size,
            target.mtime,
            target.ctime,
        ))?;
        Ok(Self {
            project: project.to_owned(),
            path,
            binding,
            kind: kind.into(),
            name,
            size: target.size,
            stamp,
        })
    }

    pub fn recheck(&self) -> Result<()> {
        let now = Self::observe(
            &self.project,
            self.path.clone(),
            &self.kind,
            self.binding.clone(),
        )?;
        ensure!(self == &now, "file changed");
        Ok(())
    }

    pub fn remember(&self, state: &crate::state::State) -> Result<Value> {
        let id = Uuid::new_v4();
        state.store(&key(id), self)?;
        Ok(json!({"project_id":self.project,"reference":id,"name":self.name}))
    }
}

pub(super) fn key(id: Uuid) -> String {
    format!("reference-{id}")
}

fn observe(path: &Path, kind: &str) -> Result<FileObservation> {
    ensure!(
        path.is_absolute() && path.to_str().is_some(),
        "invalid path"
    );
    for part in path.ancestors() {
        let metadata = part.symlink_metadata()?;
        ensure!(!metadata.is_symlink(), "symbolic link");
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(metadata.file_attributes() & 0x400 == 0, "reparse point");
        }
    }
    let file = crate::platform::owner::open_item(path)?;
    let info = FileObservation::from_file(&file)?;
    let valid = match kind {
        "file" => {
            info.kind() == EntryKind::File
                && info.links == 1
                && info.size <= 10 * 1024 * 1024 * 1024
        }
        "directory" => info.kind() == EntryKind::Directory,
        _ => false,
    };
    ensure!(valid && info.inode != 0, "wrong file kind");
    Ok(info)
}
