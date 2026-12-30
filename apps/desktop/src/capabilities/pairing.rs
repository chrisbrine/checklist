use super::{peer, reference::valid_id, selection};
use crate::{auth::Session, workspace};
use anyhow::{Context, Result, ensure};
use checklist_client_session::file_observation::{EntryKind, FileObservation};
use checklist_desktop_core::DesktopScope;
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::PathBuf};

pub struct Proposal {
    intent: Value,
    folder: PathBuf,
    project: String,
}

fn exact(value: &Value, names: &[&str]) -> Result<()> {
    let object = value.as_object().context("missing fields")?;
    ensure!(
        object.len() == names.len() && names.iter().all(|n| object.contains_key(*n)),
        "unexpected proposal fields"
    );
    Ok(())
}

fn identifier<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| valid_id(s))
        .context("invalid identifier")
}

fn uuid(value: &Value, key: &str) -> Result<()> {
    let id = checklist_client_transport::command::canonical_id(identifier(value, key)?)?;
    ensure!(!id.is_nil(), "missing identity");
    Ok(())
}

fn identity(proposal: &Value) -> Result<()> {
    exact(proposal, &["purpose", "target", "machine"])?;
    let target = &proposal["target"];
    exact(target, &["purpose", "issuer_id", "fingerprint"])?;
    ensure!(
        proposal["purpose"] == "machine_enroll" && target["purpose"] == "machine_attestation",
        "wrong purpose"
    );
    identifier(target, "issuer_id")?;
    ensure!(
        Digest::valid_hex(identifier(target, "fingerprint")?, 64),
        "invalid key fingerprint"
    );
    let machine = &proposal["machine"];
    exact(machine, &["host", "workspaces", "providers"])?;
    check_host(&machine["host"])?;
    crate::runtime::check_public(proposal)
}

fn check_host(host: &Value) -> Result<()> {
    exact(host, &["name", "platform", "computer_id"])?;
    uuid(host, "computer_id")?;
    ensure!(host["platform"] == std::env::consts::OS, "wrong platform");
    let name = host["name"].as_str().context("missing label")?;
    ensure!(
        !name.trim().is_empty()
            && name.chars().count() <= 128
            && !name.contains(['/', '\\', ':'])
            && !name.contains(char::is_control),
        "invalid computer label"
    );
    Ok(())
}

fn channel(row: &Value) -> Result<&str> {
    exact(
        row,
        &[
            "id",
            "project_id",
            "root_ref",
            "root_fingerprint",
            "permission",
            "binding_scope",
            "capabilities",
        ],
    )?;
    let scope = identifier(row, "binding_scope")?;
    ensure!(
        matches!(
            scope,
            "codex_desktop"
                | "claude_desktop"
                | "codex_cli"
                | "codex_mac"
                | "claude_mac"
                | "gemini_mac"
        ),
        "unsupported provider"
    );
    Ok(scope)
}

fn bind(row: &Value, project: &str, root: &str, folder: &FileObservation) -> Result<()> {
    ensure!(
        row["project_id"] == project
            && row["permission"] == "write"
            && row["capabilities"] == json!(["full"]),
        "different grant"
    );
    let digest = Digest::canonical(&(
        "checklist-cli-workspace-v1",
        root,
        folder.device.to_string(),
        folder.inode.to_string(),
    ))?;
    ensure!(
        row["root_fingerprint"] == digest.to_string(),
        "wrong workspace"
    );
    Ok(())
}

fn grants(machine: &Value, project: &str, folder: &FileObservation) -> Result<()> {
    let mut providers = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut roots = BTreeSet::new();
    let mut desktop = false;
    let rows = machine["workspaces"].as_array().context("missing grant")?;
    ensure!(
        (1..=32).contains(&rows.len())
            && folder.kind() == EntryKind::Directory
            && folder.inode != 0,
        "invalid grants"
    );
    for row in rows {
        let scope = channel(row)?;
        desktop |= scope.ends_with("_desktop");
        providers.insert(scope.split_once('_').context("invalid scope")?.0);
        let root = identifier(row, "root_ref")?;
        ensure!(
            roots.insert(root) && ids.insert(identifier(row, "id")?),
            "duplicate binding"
        );
        bind(row, project, root, folder)?;
    }
    ensure!(
        desktop && machine["providers"] == json!(providers),
        "missing desktop channel"
    );
    Ok(())
}

impl Proposal {
    pub(super) fn choose(scope: &DesktopScope) -> Result<Self> {
        let intent = verified()?;
        let project =
            identifier(&intent["body"]["machine"]["workspaces"][0], "project_id")?.to_owned();
        uuid(&intent["body"]["machine"]["workspaces"][0], "project_id")?;
        ensure!(scope.allows_project(Some(&project)), "unknown project");
        let folder = rfd::FileDialog::new()
            .set_title("Verify the proposed workspace")
            .pick_folder()
            .context("cancelled")?;
        Ok(Self {
            intent,
            folder,
            project,
        })
    }

    pub(super) async fn verify(self, session: &Session) -> Result<Value> {
        let context = session.machine_context()?;
        let server = &self.intent["installation"];
        ensure!(
            self.intent["origin"] == context["origin"]
                && server["server_id"] == context["server_id"]
                && server["incarnation"] == context["incarnation"],
            "wrong installation"
        );
        selection::settings(session, &self.project).await?;
        ensure!(verified()? == self.intent, "pairing channel changed");
        let proposal = &self.intent["body"];
        let folder = workspace::open(&self.folder)?;
        grants(
            &proposal["machine"],
            &self.project,
            &FileObservation::from_file(&folder)?,
        )?;
        Ok(
            json!({"verified":true,"channel_verified":true,"workspace_verified":true,"proposal":proposal}),
        )
    }
}

pub(super) fn verified() -> Result<Value> {
    let intent: Value = checklist_wire::json_input::decode_unique(&peer::proposal()?)?;
    exact(&intent, &["origin", "installation", "body"])?;
    exact(&intent["installation"], &["server_id", "incarnation"])?;
    identity(&intent["body"])?;
    Ok(intent)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_channel_requires_exact_peer_workspace_and_project() {
        let root = std::env::temp_dir().canonicalize().unwrap();
        let dir = workspace::open(&root).unwrap();
        let folder = FileObservation::from_file(&dir).unwrap();
        let fingerprint = Digest::canonical(&(
            "checklist-cli-workspace-v1",
            "root",
            folder.device.to_string(),
            folder.inode.to_string(),
        ))
        .unwrap();
        let proposal = json!({"purpose":"machine_enroll","target":{"purpose":"machine_attestation","fingerprint":"a".repeat(64),"issuer_id":"machine"},
            "machine":{"host":{"name":"Computer","platform":std::env::consts::OS,"computer_id":uuid::Uuid::new_v4()},
                "providers":["codex"],"workspaces":[{"project_id":"p","root_ref":"root","root_fingerprint":fingerprint,
                    "id":"workspace","binding_scope":"codex_desktop","permission":"write","capabilities":["full"]}]}});
        identity(&proposal).unwrap();
        let machine = &proposal["machine"];
        grants(machine, "p", &folder).unwrap();
        assert!(grants(machine, "q", &folder).is_err());
        for (key, value) in [
            ("binding_scope", json!("codex_cli")),
            ("root_fingerprint", json!("a".repeat(64))),
            ("permission", json!("read")),
            ("workspace_path", json!("/private")),
        ] {
            let mut bad = machine.clone();
            bad["workspaces"][0][key] = value;
            assert!(grants(&bad, "p", &folder).is_err());
        }
        let mut bad = proposal;
        bad["target"]["secret"] = json!("private");
        assert!(identity(&bad).is_err());
    }
}
