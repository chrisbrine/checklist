//! Folder coordinates asserted by the authenticated Linux container broker.

use super::{BrokerBinding, Digest, Installation, InvalidIdentity, Signature, identifier_valid};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerFolder {
    pub container: String,
    pub path: String,
    pub identity: (u64, u64),
}

impl ContainerFolder {
    pub fn valid_path(path: &str) -> bool {
        identifier_valid(path)
            && path
                .strip_prefix("/workspaces/")
                .is_some_and(|slug| !matches!(slug, "" | "." | "..") && !slug.contains('/'))
    }

    pub fn root_ref(&self) -> Result<String, InvalidIdentity> {
        if !Self::valid_path(&self.path) || !valid_hex(&self.container) {
            return Err(InvalidIdentity);
        }
        let digest = Digest::canonical(&(
            "checklist-container-folder-v1",
            &self.container,
            self.identity.0.to_string(),
            self.identity.1.to_string(),
        ))?;
        Ok(format!("container-folder:{digest}"))
    }

    pub fn valid_ref(root_ref: &str) -> bool {
        root_ref
            .strip_prefix("container-folder:")
            .is_some_and(valid_hex)
    }

    pub fn fingerprint(&self, root_ref: &str) -> Result<Digest, InvalidIdentity> {
        self.configured_fingerprint(root_ref, &self.path)
    }

    pub fn configured_fingerprint(
        &self,
        root_ref: &str,
        path: &str,
    ) -> Result<Digest, InvalidIdentity> {
        Digest::canonical(&[
            "checklist-container-workspace-v1",
            root_ref,
            path,
            &self.identity.0.to_string(),
            &self.identity.1.to_string(),
        ])
    }
}

fn valid_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerWorkspace {
    pub folder: ContainerFolder,
    pub fallback: BrokerBinding,
    pub bind: Option<FolderBind>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<FolderPeer>,
}

impl ContainerWorkspace {
    pub fn peer_payload<'a>(
        &'a self,
        installation: Installation,
        peer: (&'a str, i64),
        recipient: (&'a str, i64),
    ) -> Result<impl Serialize + 'a, InvalidIdentity> {
        Ok((
            "checklist-container-folder-peer-v1",
            installation.server_id,
            installation.incarnation,
            peer,
            recipient,
            self.folder.root_ref()?,
            &self.folder.path,
            &self.fallback,
            &self.bind,
        ))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FolderPeer {
    pub issuer: String,
    pub signature: Signature,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FolderBind {
    pub project_id: Uuid,
    pub session_id: Uuid,
    pub generation: i64,
    pub configured: Vec<(String, String)>,
}
