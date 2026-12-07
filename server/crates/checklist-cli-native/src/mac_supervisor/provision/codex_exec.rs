use super::{Config, Grant, Provider, Store};
use checklist_cli_native_codex::mac_exec::Account;
use checklist_client::commands::BrokerBinding;
use std::io;
use uuid::Uuid;

#[derive(PartialEq, Eq)]
pub(in crate::mac_supervisor) struct CodexExec {
    pub installation: Uuid,
    pub account: Account,
}

impl Store {
    pub(in crate::mac_supervisor) fn codex_exec(&self) -> io::Result<CodexExec> {
        self.current_config()?.codex_exec_grant()?.codex_exec()
    }

    pub(in crate::mac_supervisor) fn codex_exec_binding(
        &self,
        expected: &CodexExec,
        thread: Uuid,
    ) -> io::Result<BrokerBinding> {
        let current = self.current_config()?;
        let grant = current.codex_exec_grant()?;
        if grant.codex_exec()? != *expected {
            return Err(refused());
        }
        grant.binding(thread)
    }
}

impl Config {
    pub(super) fn codex_exec_grant(&self) -> io::Result<&Grant> {
        let installation = self
            .cli_installation
            .filter(|id| !id.is_nil())
            .ok_or_else(refused)?;
        let mut grants = self.grants.iter().filter(|grant| {
            grant.provider == Provider::CodexCli && grant.native_installation == installation
        });
        grants
            .next()
            .filter(|_| grants.next().is_none())
            .ok_or_else(refused)
    }
}

impl Grant {
    pub(super) fn codex_exec(&self) -> io::Result<CodexExec> {
        if self.uid == 0 || self.gid == 0 || !self.workspace_path.is_absolute() {
            return Err(refused());
        }
        Ok(CodexExec {
            installation: self.native_installation,
            account: Account {
                uid: self.uid,
                gid: self.gid,
                workspace: self.workspace_path.clone(),
            },
        })
    }
}

fn refused() -> io::Error {
    io::Error::other("Mac Codex exec has no unique protected launch grant")
}
