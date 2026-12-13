use super::{BrokerBinding, MacStore, Path, Provider, Uuid, io};
use checklist_cli_native_proof::macos::{processes::executable, signature};
use std::os::{
    fd::AsFd,
    unix::fs::{MetadataExt, OpenOptionsExt},
};
impl MacStore {
    pub fn codex_grant(
        &self,
        owner: (u32, u32),
        workspace: &Path,
        thread: Uuid,
    ) -> io::Result<BrokerBinding> {
        self.current_config()?
            .desktop_grant(owner, Provider::Codex, workspace)?
            .binding(thread)
    }

    pub fn local_grant(
        &self,
        provider: Provider,
        owner: (u32, u32),
        path: &Path,
        conversation: Uuid,
        code: [u8; 20],
    ) -> io::Result<BrokerBinding> {
        let config = self.current_config()?;
        let grant = config.desktop_grant(owner, provider, path)?;
        let code: String = code.iter().map(|b| format!("{b:02x}")).collect();
        if !grant.root_ref.starts_with(&format!("mac-{code}-"))
            || !matches!(
                provider,
                Provider::ClaudeMac | Provider::CodexMac | Provider::GeminiMac
            )
        {
            return Err(io::Error::other(
                "Mac client build needs an approved workspace pin",
            ));
        }
        grant.binding(conversation)
    }
}

impl Provider {
    pub fn identify_local(pid: u32, home: &std::path::Path) -> Option<Provider> {
        let path = executable(pid)?;
        if path.starts_with(home.join(".local/share/claude/versions"))
            && signature::verifies(pid, &path, true)
        {
            Some(Provider::ClaudeMac)
        } else if path.file_name()? == "codex"
            && !path.starts_with("/Applications")
            && !path.starts_with(home.join("Applications"))
            && signature::verifies(pid, &path, false)
        {
            Some(Provider::CodexMac)
        } else if path == home.join(".local/bin/agy") && signature::verifies_gemini(pid, &path) {
            Some(Provider::GeminiMac)
        } else {
            None
        }
    }

    pub fn protected_root(path: &Path, owner: (u32, u32), pin: (u64, u64)) -> io::Result<()> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        let info = file.metadata()?;
        if (info.uid(), info.gid()) != owner
            || (info.dev(), info.ino()) != pin
            || info.mode() & 0o777 != 0o700
        {
            return Err(io::Error::other("Mac provider workspace changed"));
        }
        super::reject_extended_acl(file.as_fd())
    }
}
