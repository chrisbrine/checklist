//! Isolated process only. Keep the main view until a second view has restored
//! its own navigation, then exercise capture after destroying both workspaces.
use super::*;

#[derive(Default)]
pub(in crate::window) struct Checks {
    phase: usize,
    primary: Option<WindowId>,
    report: Option<WindowState>,
}

impl Checks {
    pub(super) fn phase(&self) -> usize {
        self.phase
    }
}

impl Manager {
    pub(super) fn verification(&self, script: String) -> String {
        if self.checks.phase == 0 {
            return script;
        }
        let test = include_str!("checks.js").replace("__PHASE__", &self.checks.phase.to_string());
        script.replace(
            "await place(\"desktop-ready\");",
            &format!("await place(\"desktop-ready\");\n{test}"),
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
        let first = self.windows.remove(&primary).context("missing primary")?;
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

    fn finish_probe(&mut self) -> Result<bool> {
        self.checks
            .report
            .take()
            .context("missing native report")?
            .finish()?;
        Ok(true)
    }

    pub(super) fn advance(&mut self, target: &Target, id: WindowId) -> Result<bool> {
        let primary = self.checks.primary.context("missing workspace probe")?;
        ensure!(id != primary, "unexpected primary close");
        let phase = self.checks.phase;
        self.close(id)?;
        self.checks.phase += 1;
        match phase {
            1 => {
                self.verify_primary(primary)?;
                self.create(target, Action::Reopen, None)?;
            }
            2 | 3 => {
                if phase == 2 {
                    self.release_primary(primary)?;
                }
                self.create(target, Action::Capture, None)?;
            }
            4 => return self.finish_probe(),
            _ => anyhow::bail!("unexpected window probe step"),
        }
        Ok(false)
    }
}

use anyhow::Context;
