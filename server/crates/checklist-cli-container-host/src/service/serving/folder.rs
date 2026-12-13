use super::{Process, Sessions, Workspace};
use crate::Refusal;
use crate::service::workspace::dir_identity;
use checklist_cli_container_relay::workspace_bind;
use checklist_client::commands::{
    BrokerBinding, ContainerFolder, ContainerWorkspace, Enrollment, FolderBind, Machine,
    mcp::{
        channel::{BeforeDispatch, BrokerIo, BrokerReply, Disposition},
        tool_error,
    },
};
use serde_json::Value;
use std::io;
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    time::Instant,
};
use uuid::Uuid;

impl Sessions<'_> {
    pub(super) fn add_folder_tool(&self, schemas: &mut Vec<Value>) {
        if !self.channel.read_only {
            schemas.push(workspace_bind::schema());
        }
    }

    pub(super) fn fallback_binding(&self, thread: Uuid) -> Option<BrokerBinding> {
        self.store.binding(
            &self.workspace.path,
            self.channel.provider.container_scope(),
            thread,
            None,
            None,
        )
    }

    pub(super) async fn resolve_folder(
        &self,
        machine: &Machine,
        fallback: &BrokerBinding,
        thread: Uuid,
    ) -> io::Result<Option<(Workspace, BrokerBinding)>> {
        if self.channel.read_only || self.workspace.repo_bound {
            return Ok(None);
        }
        let folder = match self.observed_folder() {
            Ok(folder) => folder,
            Err(Refusal::NoWorkspace) => return Ok(None),
            Err(error) => return Err(io::Error::other(error.code())),
        };
        self.current(thread, false)?;
        let mut request = ContainerWorkspace {
            folder,
            fallback: fallback.clone(),
            bind: None,
        };
        let mut reply = machine
            .container_workspace(&request)
            .await
            .map_err(io::Error::other)?;
        let Some(data) = reply.get_mut("data") else {
            return Err(io::Error::other("container folder resolution refused"));
        };
        if data.is_null() {
            return Ok(None);
        }
        let binding = serde_json::from_value(data["binding"].take()).map_err(io::Error::other)?;
        request.folder = self
            .observed_folder()
            .map_err(|error| io::Error::other(error.code()))?;
        Ok(Some((self.workspace.bound_folder(request.folder), binding)))
    }

    pub(super) async fn bind_folder(
        &self,
        thread: Uuid,
        enrolled: &Enrollment,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        deadline: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        let id = &request["id"];
        let reply = |result| Ok(Some((result, Disposition::Continue)));
        let refuse = |code, message| tool_error(id.clone(), code, message, None);
        let Some(project) = workspace_bind::project(&request) else {
            return reply(refuse("INVALID_INPUT", "Supply the target project's UUID."));
        };
        let folder = match self.observed_folder() {
            Ok(folder) => folder,
            Err(error) => {
                return reply(refuse(
                    error.code(),
                    "Open a conversation at the root of a top-level /workspaces folder.",
                ));
            }
        };
        let wire = self.bind_request(thread, folder, enrolled, project)?;
        let outcome = io
            .before_dispatch(id, deadline, self.send_bind(thread, &wire))
            .await?;
        match outcome {
            BeforeDispatch::Closed => Ok(None),
            BeforeDispatch::Finished(Ok(value)) => reply(workspace_bind::reply(id, value)),
            _ => reply(refuse(
                "WORKSPACE_BIND_OUTCOME_UNKNOWN",
                "Retry with the same project and folder.",
            )),
        }
    }

    fn bind_request(
        &self,
        thread: Uuid,
        folder: ContainerFolder,
        enrolled: &Enrollment,
        project_id: Uuid,
    ) -> io::Result<ContainerWorkspace> {
        let fallback = self
            .fallback_binding(thread)
            .ok_or_else(|| io::Error::other("workspace_binding"))?;
        let (session_id, generation) = enrolled.recipient_identity();
        let configured = self.configured_roots(&folder);
        let bind = FolderBind {
            project_id,
            session_id: Uuid::parse_str(session_id).map_err(io::Error::other)?,
            generation: generation.parse().map_err(io::Error::other)?,
            configured,
        };
        Ok(ContainerWorkspace {
            folder,
            fallback,
            bind: Some(bind),
        })
    }

    async fn send_bind(&self, thread: Uuid, request: &ContainerWorkspace) -> io::Result<Value> {
        let machine = self.store.machine().await?;
        self.current(thread, false)?;
        self.observed_folder()
            .map_err(|error| io::Error::other(error.code()))?;
        machine
            .container_workspace(request)
            .await
            .map_err(io::Error::other)
    }

    fn configured_roots(&self, folder: &ContainerFolder) -> Vec<(String, String)> {
        let root = self.cwd_process().root();
        self.channel
            .configured
            .iter()
            .filter(|(_, path)| dir_identity(&root, path) == Some(folder.identity))
            .filter_map(|(issuer, path)| {
                let store = self.issuers.get(issuer).ok()??;
                let id = store.configured_workspace_id(path)?;
                Some((id.to_owned(), path.clone()))
            })
            .collect()
    }

    fn observed_folder(&self) -> Result<ContainerFolder, Refusal> {
        self.workspace
            .folder(&self.cwd_process(), &self.channel.container.id)
    }

    fn cwd_process(&self) -> Process {
        let channel = self.channel;
        let pid = if self.workspace.shared.is_some() {
            channel.shim.0
        } else {
            channel.parent.0
        };
        Process::new(&channel.proc, pid)
    }
}
