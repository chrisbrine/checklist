// A Swift method and its typed route are separate signing inputs. Reject
// disagreement before any import and never send a typed write by method name.
use super::Original;
use anyhow::{Context, Result, ensure};
use checklist_wire::{browser_selector, browser_write::owner_http_write_method};
use serde_json::Value;

impl Original {
    fn select_project(&self, parts: &mut [String]) -> Result<()> {
        let project = self
            .target
            .project
            .as_deref()
            .context("missing upload project")?;
        ensure!(
            parts.get(2).map(String::as_str) == Some(project),
            "upload scope mismatch"
        );
        parts[2] = browser_selector::encode(project).context("invalid project")?;
        Ok(())
    }

    pub(super) fn desktop_route(&self, args: &Value) -> Result<String> {
        let Some(segments) = &self.route else {
            validate_named(&self.method)?;
            return Ok(self.method.clone());
        };
        let mut parts = segments.clone();
        match parts.get(1).map(String::as_str) {
            Some("projects") => self.select_project(&mut parts)?,
            Some("auth") => validate_identity(&parts, args)?,
            Some("backups") if self.method == "backup_export" => {
                validate_backup(&parts, args)?;
                return Ok(self.method.clone());
            }
            _ => anyhow::bail!("unknown legacy route"),
        }
        let path = format!("/{}", parts.join("/"));
        let (method, _) = owner_http_write_method(&path).context("unsupported legacy write")?;
        ensure!(self.method == method, "legacy method mismatch");
        if method == "upload_commit" {
            ensure!(args["upload_id"] == parts[4], "upload ID mismatch");
        }
        Ok(path)
    }
}

fn validate_identity(parts: &[String], args: &Value) -> Result<()> {
    ensure!(
        parts
            .iter()
            .all(|part| !part.contains(['/', '?', '#', '%', '\\'])),
        "invalid identity path"
    );
    if let [_, _, resource, id, action] = parts {
        let expected = match (resource.as_str(), action.as_str()) {
            ("issuers", "key-approvals") => &args["target"]["issuer_id"],
            ("issuers", _) => &args["issuer_id"],
            ("computers", "rename") => &args["computer_id"],
            _ => anyhow::bail!("invalid identity operation"),
        };
        ensure!(expected.as_str() == Some(id), "identity mismatch");
    }
    Ok(())
}

fn validate_named(method: &str) -> Result<()> {
    ensure!(
        method
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
        "invalid legacy command name"
    );
    Ok(())
}

fn validate_backup(parts: &[String], args: &Value) -> Result<()> {
    ensure!(
        parts.len() == 4 && parts[3] == "export" && args["backup_id"] == parts[2],
        "backup mismatch"
    );
    Ok(())
}
