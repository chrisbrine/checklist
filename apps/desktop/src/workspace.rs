//! Verify the chosen directory against a live, server-verified machine grant.
//! Selection cannot create a grant, bind a different directory or expose a path.
use crate::auth::Session;
use anyhow::{Context, Result, ensure};
use checklist_client_session::file_observation::{EntryKind, FileObservation};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use std::{fs::File, path::Path};
use uuid::Uuid;

pub struct Selection {
    pub project: String,
    folder: File,
}

impl Selection {
    pub fn pick(project: &str) -> Result<Option<Self>> {
        let Some(folder) = rfd::FileDialog::new()
            .set_title("Verify enrolled workspace")
            .pick_folder()
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            project: project.into(),
            folder: open(&folder)?,
        }))
    }

    pub async fn verify(self, session: &Session) -> Result<Value> {
        let selector =
            checklist_wire::browser_selector::encode(&self.project).context("invalid project")?;
        let path = crate::runtime::native_path(&format!("/v1/projects/{selector}/settings"))?;
        let response = session.transport.read(&path, None).await?;
        ensure!(response.status == 200, "workspace unavailable");
        let value: Value =
            serde_json::from_str(response.body.as_deref().context("missing settings")?)?;
        let data = &value["data"];
        ensure!(data["id"] == self.project, "project changed");
        check(&self.folder, &data["workspace_binding"])
    }
}

pub(crate) fn open(path: &Path) -> Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x02000000 | 0x00200000); // backup semantics and open reparse point
    }
    Ok(options.open(path)?)
}

fn fingerprint(folder: &File, root: Uuid) -> Result<Digest> {
    let observed = FileObservation::from_file(folder)?;
    ensure!(
        !root.is_nil() && observed.kind() == EntryKind::Directory && observed.inode != 0,
        "invalid directory"
    );
    Ok(Digest::canonical(&(
        "checklist-cli-workspace-v1",
        root,
        observed.device.to_string(),
        observed.inode.to_string(),
    ))?)
}

pub(crate) fn check(folder: &File, binding: &Value) -> Result<Value> {
    for key in ["revision", "machine_generation", "machine_grant_generation"] {
        ensure!(
            binding[key].as_i64().unwrap_or_default() > 0,
            "missing machine grant"
        );
    }
    let text = |key: &str| {
        binding[key]
            .as_str()
            .filter(|v| !v.is_empty())
            .context("invalid machine binding")
    };
    text("machine_id")?;
    let root = Uuid::parse_str(text("root_ref")?)?;
    ensure!(
        fingerprint(folder, root)?.to_string() == text("root_fingerprint")?,
        "wrong workspace"
    );
    Ok(json!({"verified":true,"label":text("label")?}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proof_checks_grant_and_directory_identity() {
        let path = std::env::temp_dir();
        let dir = open(&path).unwrap();
        let root = Uuid::new_v4();
        let mut binding = json!({"revision":1,"machine_generation":1,"machine_grant_generation":2,
            "machine_id":"machine","root_ref":root,"root_fingerprint":fingerprint(&dir,root).unwrap().to_string(),"label":"Game"});
        assert_eq!(
            check(&dir, &binding).unwrap(),
            json!({"verified":true,"label":"Game"})
        );
        let other = path.join(Uuid::new_v4().to_string());
        std::fs::create_dir(&other).unwrap();
        assert!(check(&open(&other).unwrap(), &binding).is_err());
        binding["machine_grant_generation"] = json!(0);
        assert!(check(&dir, &binding).is_err());
        assert!(check(&dir, &Value::Null).is_err());
    }
}
