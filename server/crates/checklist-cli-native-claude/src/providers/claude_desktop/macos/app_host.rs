use super::*;
use checklist_client::commands::BrokerBinding;

impl RegisteredHost {
    pub fn bind_app(
        target: Target,
        proof: &ClaudeLaunch,
        listener: &UnixListener,
        authority: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Option<Self> {
        let peer = proof.endpoint.peer;
        let live = MacProcess::read(peer.pid)?;
        let (started, _) = proof.worker_identity();
        let version = proof.worker_pid_version();
        let expected = BrokerBinding::claude_desktop_worker_generation(
            &target.installation,
            peer.pid,
            (peer.uid, live.gid),
            started,
            Some(version),
        )
        .ok()?;
        if target.provider != Provider::Claude
            || target.conversation != expected
            || live.version != version
        {
            return None;
        }
        let workspace = proof.workspace.path.clone();
        let executable = proof.worker_executable.clone();
        let root = account_home(peer.uid)?.join(".claude/sessions");
        let reported_uuid = proof.endpoint.conversation;
        let endpoint =
            observe_endpoint(&target, reported_uuid, &executable, &root, &workspace, peer)?;
        if endpoint.path != proof.endpoint.path
            || endpoint.device != proof.endpoint.device
            || endpoint.inode != proof.endpoint.inode
        {
            return None;
        }
        Some(Self {
            target,
            reported_uuid,
            executable,
            root,
            workspace,
            endpoint,
            reply: machine_callback(listener)?,
            worker_version: Some(version),
            authority: Some(Box::new(authority)),
        })
    }
}

fn machine_callback(listener: &UnixListener) -> Option<String> {
    let addr = listener.local_addr().ok()?;
    let path = addr.as_pathname()?;
    let parent = path.parent()?;
    if parent != Path::new("/Library/ChecklistMachine") {
        return None;
    }
    let dir = std::fs::symlink_metadata(parent).ok()?;
    let socket = std::fs::symlink_metadata(path).ok()?;
    (dir.is_dir()
        && dir.uid() == 0
        && dir.mode() & 0o022 == 0
        && socket.file_type().is_socket()
        && socket.uid() == 0)
        .then(|| format!("uds:{}", path.display()))
}

impl ClaudeHost for RegisteredHost {
    fn endpoint(&self, target: &Target) -> Option<Endpoint> {
        if target != &self.target
            || self.authority.as_ref().is_some_and(|check| !check())
            || self.worker_version.is_some_and(|version| {
                MacProcess::read(self.endpoint.peer.pid)
                    .is_none_or(|worker| worker.version != version)
            })
        {
            return None;
        }
        let current = observe_endpoint(
            target,
            self.reported_uuid,
            &self.executable,
            &self.root,
            &self.workspace,
            self.endpoint.peer,
        )?;
        (current == self.endpoint).then_some(current)
    }

    fn reply_address(&self) -> &str {
        &self.reply
    }

    async fn write(&self, endpoint: &Endpoint, frame: &[u8]) -> PeerWrite {
        write(&self.endpoint, frame, || {
            self.endpoint(&self.target).as_ref() == Some(endpoint)
        })
        .await
    }
}
