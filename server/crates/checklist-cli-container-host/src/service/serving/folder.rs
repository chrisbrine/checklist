use super::{Sessions, Workspace};
use crate::Refusal;
use checklist_cli_container_relay::{Tools, workspace_bind};
use checklist_client::commands::{
    BrokerBinding, ContainerFolder, ContainerWorkspace, Enrollment, FolderBind, FolderPeer,
    Machine,
    mcp::{
        channel::{BeforeDispatch, BrokerIo, BrokerReply, Disposition},
        listing::REQUEST_CANCELLED,
        rpc_error, tool_error,
    },
};
use serde_json::Value;
use std::{collections::BTreeSet, io, sync::Arc};
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    time::Instant,
};
use uuid::Uuid;

impl Sessions<'_> {
    /// The bindable `/workspaces/<slug>` folder of the provider's cwd, for a writable
    /// channel without an approved checkout (CL-677). It need not be bound yet.
    pub(super) fn dynamic_folder_path(&self) -> Option<String> {
        if self.channel.read_only || self.workspace.repo_bound {
            return None;
        }
        self.observed_folder().ok().map(|folder| folder.path)
    }

    /// The shared catalog as it is, and `workspace_bind` after it on a writable channel.
    pub(super) fn with_folder_tool(&self, shared: Arc<[Value]>) -> Tools {
        let host = (!self.channel.read_only).then(workspace_bind::schema);
        Tools {
            shared,
            host: host.into_iter().collect(),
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
            Err(Refusal::NoWorkspace | Refusal::WorkspaceAlreadyApproved) => return Ok(None),
            Err(error) => return Err(io::Error::other(error.code())),
        };
        self.current(thread, false).await?;
        let mut request = self.folder_request(folder, fallback.clone(), None);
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
            Err(error) => return reply(workspace_bind::folder_refusal(id, error)),
        };
        let wire = self.bind_request(thread, folder, enrolled, project)?;
        let outcome = io
            .before_dispatch(id, deadline, self.send_bind(thread, &wire))
            .await?;
        match outcome {
            BeforeDispatch::Closed => Ok(None),
            BeforeDispatch::Cancelled => reply(rpc_error(
                id.clone(),
                REQUEST_CANCELLED,
                "Checklist request cancelled.",
            )),
            BeforeDispatch::Finished(Ok(value)) => reply(workspace_bind::reply(id, value)),
            BeforeDispatch::Finished(Err(_)) | BeforeDispatch::Expired => reply(refuse(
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
        let bind = FolderBind {
            project_id,
            session_id: Uuid::parse_str(session_id).map_err(io::Error::other)?,
            generation: generation.parse().map_err(io::Error::other)?,
            configured: Vec::new(),
        };
        Ok(self.folder_request(folder, fallback, Some(bind)))
    }

    fn folder_request(
        &self,
        folder: ContainerFolder,
        fallback: BrokerBinding,
        bind: Option<FolderBind>,
    ) -> ContainerWorkspace {
        let mut request = ContainerWorkspace {
            folder,
            fallback,
            bind,
            peers: Vec::new(),
        };
        request.peers = self.folder_peers(&request);
        request
    }

    async fn send_bind(&self, thread: Uuid, request: &ContainerWorkspace) -> io::Result<Value> {
        let machine = self.store.machine().await?;
        self.current(thread, false).await?;
        self.observed_folder()
            .map_err(|error| io::Error::other(error.code()))?;
        machine
            .container_workspace(request)
            .await
            .map_err(io::Error::other)
    }

    fn observed_folder(&self) -> Result<ContainerFolder, Refusal> {
        let cwd = (self.read_cwd)(&self.channel.cwd_process(self.workspace))?;
        self.workspace
            .folder(cwd, &self.channel.container.id, &self.channel.configured)
    }

    fn folder_peers(&self, request: &ContainerWorkspace) -> Vec<FolderPeer> {
        // The channel contains only issuers configured for its admitted Docker container.
        self.channel
            .configured
            .iter()
            .map(|(issuer, _)| issuer.as_str())
            .filter(|issuer| *issuer != self.channel.issuer)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|issuer| {
                self.issuers
                    .get(issuer)
                    .ok()??
                    .folder_peer(issuer, self.store, request)
            })
            .collect()
    }
}
