//! The folder of a container conversation: the coordinates that the authenticated Linux
//! broker asserts, the key that recognises it later, and the server's answer about it.

mod lasting;

pub use lasting::{FolderMarks, LastingFolder};

use checklist_domain::identity::{
    BrokerBinding, Digest, Installation, InvalidIdentity, Signature, identifier_valid,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerFolder {
    pub container: String,
    pub path: String,
    pub identity: (u64, u64),
    /// Sent by a host that recognises the folder after a recreated container (CL-1027).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lasting: Option<LastingFolder>,
}

impl ContainerFolder {
    pub fn valid_path(path: &str) -> bool {
        identifier_valid(path)
            && path
                .strip_prefix("/workspaces/")
                .is_some_and(|slug| !matches!(slug, "" | "." | "..") && !slug.contains('/'))
    }

    pub fn root_ref(&self) -> Result<String, InvalidIdentity> {
        if !Self::valid_path(&self.path) || !Digest::valid_hex(&self.container, 64) {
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

    /// The folder's lasting key, or `None` for an older host or a file system that gives
    /// no lasting marks. The path is not part of it: it must match on its own.
    pub fn key(&self) -> Result<Option<String>, InvalidIdentity> {
        self.lasting
            .as_ref()
            .map_or(Ok(None), LastingFolder::folder_key)
    }

    pub fn valid_ref(root_ref: &str) -> bool {
        root_ref
            .strip_prefix("container-folder:")
            .is_some_and(|tag| Digest::valid_hex(tag, 64))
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
    ) -> Result<impl Serialize + use<>, InvalidIdentity> {
        let folder = &self.folder;
        let mut payload = vec![
            json!("checklist-container-folder-peer-v1"),
            json!(installation.server_id),
            json!(installation.incarnation),
            json!(peer),
            json!(recipient),
            json!(folder.root_ref()?),
            json!(folder.path),
            json!(self.fallback),
            json!(self.bind),
        ];
        // The peer also vouches for the lasting facts. A signature without them does not.
        if let Some(lasting) = &folder.lasting {
            payload[0] = json!("checklist-container-folder-peer-v2");
            payload.push(json!(lasting));
        }
        Ok(Value::Array(payload))
    }
}

/// What the server knows about the folder of a conversation (CL-1027). Only a host that
/// sends `ContainerFolder::lasting` gets it.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FolderAnswer {
    pub state: FolderState,
    /// The conversation enrolled in this folder before and cannot go on with that binding.
    pub conversation_stopped: bool,
    pub binding: Option<BrokerBinding>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderState {
    /// The answer carries the binding.
    Bound,
    /// Bound now, but this conversation keeps its earlier enrollment on the home workspace.
    BoundForNewConversations,
    NotBound,
    /// A binding fits this path or this folder, but not both, so the folder was moved,
    /// replaced or restored.
    NotRecognised,
    /// Bindings of more than one project fit.
    Ambiguous,
    /// The binding's issuer was replaced or lost the project, or a backup was restored. The
    /// asking issuer can bind the folder to the same project again.
    BindingEnded,
    /// The bound project is archived, or the agent service lost its access to it.
    ProjectClosed,
    /// The owner revoked a binding of this folder.
    Revoked,
    /// The binding is valid, but Checklist ended this conversation or its access.
    ConversationEnded,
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
