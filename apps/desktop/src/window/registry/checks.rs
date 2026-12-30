//! Isolated process only. Keep the main view until a second view has restored
//! its own navigation, then exercise capture after destroying both workspaces.
use super::*;

#[derive(Default)]
pub(in crate::window) struct Checks {
    phase: usize,
    primary: Option<WindowId>,
    report: Option<WindowState>,
    loopback: bool,
}

impl Checks {
    pub(super) fn phase(&self) -> usize {
        self.phase
    }
}

impl Manager {
    pub(in crate::window) fn seed(&mut self, probe: &Option<Probe>) -> Result<()> {
        self.checks.loopback = probe.as_ref().is_some_and(|p| p.verified.is_some());
        if self.checks.loopback {
            use base64::{Engine, engine::general_purpose::STANDARD};
            let form =
                "strip-note:task:51f50efac6b1b2b7b9ea1b463876fdee9895b9cdc869984d27cda0a25bb8030c";
            let content = STANDARD.encode(br#"{"body":"Imported draft"}"#);
            let fixture = json!({"commands":[],"drafts":[{"content":content,
                "target":{"projectID":"desktop-smoke","form":form}}]});
            crate::journal::legacy_mac::migrate(&self.state, || Ok(serde_json::to_vec(&fixture)?))?;
        }
        Ok(())
    }

    pub(super) fn verification(&self, script: String) -> String {
        let script = script.replace("__SMOKE__", &self.smoke.to_string());
        if !self.smoke {
            return script;
        }
        let compete =
            include_str!("compete.js").replace("__PHASE__", &self.checks.phase.to_string());
        if self.checks.phase == 0 {
            return script.replace(r#"await place("smoke-receipt");"#, &compete);
        }
        let test = include_str!("checks.js")
            .replace("__PHASE__", &self.checks.phase.to_string())
            .replace("__LOOPBACK__", &self.checks.loopback.to_string());
        script.replace(
            "await place(\"desktop-ready\");",
            &format!("await place(\"desktop-ready\");\n{compete}\n{test}"),
        )
    }

    pub(super) fn verified(&mut self, target: &Target, id: WindowId) -> Result<bool> {
        if !self.smoke {
            return Ok(true);
        }
        if self.checks.primary == Some(id) {
            return Ok(false);
        }
        #[cfg(checklist_mac_bundle)]
        Hooks::verify_window()?;
        ensure!(self.checks.phase == 0, "repeated smoke completion");
        self.checks.primary = Some(id);
        self.checks.phase = 1;
        self.create(target, Action::New, None)?;
        Ok(false)
    }

    fn release_primary(&mut self, primary: WindowId) -> Result<()> {
        let mut first = self.windows.remove(&primary).context("missing primary")?;
        first.gui.page.worker.close();
        self.checks.report = Some(first.gui);
        drop(first.web);
        drop(first.win);
        ensure!(self.windows.is_empty(), "workspace leaked");
        Ok(())
    }

    fn verify_primary(&self, primary: WindowId) -> Result<()> {
        ensure!(
            self.windows.len() == 1 && self.windows.contains_key(&primary),
            "workspace closed"
        );
        Ok(())
    }

    fn after_capture(&mut self, target: &Target) -> Result<bool> {
        if !self.checks.loopback {
            return self.finish_probe();
        }
        self.create(target, Action::Capture, None)?;
        Ok(false)
    }

    fn finish_probe(&mut self) -> Result<bool> {
        self.checks
            .report
            .take()
            .context("missing native report")?
            .finish()?;
        Ok(true)
    }

    fn close_secondary(&mut self, id: WindowId) -> Result<WindowId> {
        let primary = self.checks.primary.context("missing workspace probe")?;
        ensure!(id != primary, "unexpected primary close");
        self.close(id)?;
        Ok(primary)
    }

    pub(super) fn advance(&mut self, target: &Target, id: WindowId) -> Result<bool> {
        let primary = self.close_secondary(id)?;
        let phase = self.checks.phase;
        self.checks.phase += 1;
        match phase {
            1 => {
                self.verify_primary(primary)?;
                self.create(target, Action::Reopen, None)?;
            }
            2 => {
                self.release_primary(primary)?;
                self.create(target, Action::Capture, None)?;
            }
            3 => self.create(target, Action::Capture, None)?,
            4 => return self.after_capture(target),
            5 => return self.finish_probe(),
            _ => anyhow::bail!("unexpected window probe step"),
        }
        Ok(false)
    }
}

use anyhow::Context;

pub(super) fn check_failure(smoke: bool, signal: &Signal) -> Result<()> {
    let (true, Signal::Message(raw)) = (smoke, signal) else {
        return Ok(());
    };
    if let Some(stage) = raw.strip_prefix("smoke-timeout:") {
        anyhow::bail!(
            "desktop smoke timed out waiting for {}",
            smoke_reason(stage)
        );
    }
    if let Some(stage) = raw.strip_prefix("smoke-error:") {
        anyhow::bail!("desktop smoke failed at {}", smoke_reason(stage));
    }
    Ok(())
}

fn smoke_reason(stage: &str) -> &str {
    match stage {
        "adapter" | "workspace" | "ticket" | "upload" | "inbox" | "request receipts"
        | "composer" | "workspace checks" => stage,
        "answer event" | "answer row" | "answer count" | "cancel event" | "cancel row"
        | "cancel count" => stage,
        _ => "unknown step",
    }
}

#[test]
fn probe_reports_only_known_steps() {
    assert!(check_failure(true, &Signal::Message("ordinary message".into())).is_ok());
    for (input, expected) in [
        (
            "smoke-timeout:answer event",
            "desktop smoke timed out waiting for answer event",
        ),
        ("smoke-error:upload", "desktop smoke failed at upload"),
        (
            "smoke-error:upload:private",
            "desktop smoke failed at unknown step",
        ),
    ] {
        let signal = Signal::Message(input.into());
        assert!(check_failure(false, &signal).is_ok());
        assert_eq!(
            check_failure(true, &signal).unwrap_err().to_string(),
            expected
        );
    }
}
