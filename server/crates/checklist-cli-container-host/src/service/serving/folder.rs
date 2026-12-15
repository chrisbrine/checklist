use super::{Sessions, Workspace};
use crate::Refusal;
use checklist_cli_container_relay::workspace_bind;
use checklist_client::commands::mcp::channel::{
    BeforeDispatch, BrokerIo, BrokerReply, Disposition,
};
use checklist_client::commands::mcp::tool_error;
use checklist_client::commands::{
    BrokerBinding, ContainerFolder, ContainerWorkspace, Enrollment, FolderBind, Machine,
};
use serde_json::Value;
use std::{collections::BTreeSet, io};
use tokio::io::{AsyncBufRead, AsyncWrite};
use tokio::time::Instant;
use uuid::Uuid;

impl Sessions<'_> {
    pub(super) fn dynamic_folder_path(&self) -> Option<String> {
        let ok = !self.channel.read_only && !self.workspace.repo_bound;
        ok.then(|| self.observed_folder().ok().map(|f| f.path))
            .flatten()
    }

    pub(super) fn add_folder_tool(&self, schemas: &mut Vec<Value>) {
        if !self.channel.read_only {
            schemas.push(workspace_bind::schema());
        }
    }

    pub(super) fn fallback_binding(&self, thread: Uuid) -> Option<BrokerBinding> {
        let scope = self.channel.provider.container_scope();
        self.store
            .binding(&self.workspace.path, scope, thread, None, None)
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
        self.current(thread, false)?;
        let req = self.folder_request(folder, fallback.clone(), None);
        let mut reply = machine
            .container_workspace(&req)
            .await
            .map_err(io::Error::other)?;
        let err = || io::Error::other("container folder resolution refused");
        let data = reply.get_mut("data").ok_or_else(err)?;
        if data.is_null() {
            return Ok(None);
        }
        let binding = serde_json::from_value(data["binding"].take()).map_err(io::Error::other)?;
        let folder = self
            .observed_folder()
            .map_err(|e| io::Error::other(e.code()))?;
        Ok(Some((self.workspace.bound_folder(folder), binding)))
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
        let refuse = |code, msg| tool_error(id.clone(), code, msg, None);
        let Some(project_id) = workspace_bind::project(&request) else {
            return reply(refuse("INVALID_INPUT", "Supply the target project's UUID."));
        };
        let folder = match self.observed_folder() {
            Ok(folder) => folder,
            Err(error) => return reply(workspace_bind::folder_refusal(id, error)),
        };
        let err = || io::Error::other("workspace_binding");
        let fallback = self.fallback_binding(thread).ok_or_else(err)?;
        let (sid, epoch) = enrolled.recipient_identity();
        let session_id = Uuid::parse_str(sid).map_err(io::Error::other)?;
        let generation = epoch.parse().map_err(io::Error::other)?;
        let bind = FolderBind {
            project_id,
            session_id,
            generation,
            configured: Vec::new(),
        };
        let wire = self.folder_request(folder, fallback, Some(bind));
        let send = async {
            let machine = self.store.machine().await?;
            self.current(thread, false)?;
            self.observed_folder()
                .map_err(|e| io::Error::other(e.code()))?;
            machine
                .container_workspace(&wire)
                .await
                .map_err(io::Error::other)
        };
        match io.before_dispatch(id, deadline, send).await? {
            BeforeDispatch::Closed => Ok(None),
            BeforeDispatch::Finished(Ok(value)) => reply(workspace_bind::reply(id, value)),
            _ => reply(refuse(
                "WORKSPACE_BIND_OUTCOME_UNKNOWN",
                "Retry with the same project and folder.",
            )),
        }
    }

    fn folder_request(
        &self,
        folder: ContainerFolder,
        fallback: BrokerBinding,
        bind: Option<FolderBind>,
    ) -> ContainerWorkspace {
        let mut req = ContainerWorkspace {
            folder,
            fallback,
            bind,
            peers: Vec::new(),
        };
        let names = self.channel.configured.iter().map(|(i, _)| i.as_str());
        let peers: BTreeSet<&str> = names.filter(|i| *i != self.channel.issuer).collect();
        let sign = |i: &str| self.issuers.get(i).ok()??.folder_peer(i, self.store, &req);
        req.peers = peers.into_iter().filter_map(sign).collect();
        req
    }

    fn observed_folder(&self) -> Result<ContainerFolder, Refusal> {
        let proc = self.channel.cwd_process(self.workspace);
        let (id, cfg) = (&self.channel.container.id, &self.channel.configured);
        self.workspace.folder(&proc, id, cfg)
    }
}
