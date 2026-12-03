use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use crate::Result;

mod flags;
pub(crate) mod wrapper;

pub(crate) fn collect(
    root: &Path,
    target: Option<&str>,
    assembled: bool,
    strict: bool,
    editions: &BTreeSet<&str>,
) -> Result<Vec<u8>> {
    let workspace = root.join("server");
    let mut command = Command::new("cargo");
    wrapper::configure(&mut command)?;
    command
        .current_dir(&workspace)
        .env("CLIPPY_CONF_DIR", &workspace)
        .env("SQLX_OFFLINE", "true")
        .args([
            "clippy",
            "--locked",
            "--workspace",
            "--all-targets",
            "--keep-going",
            "--message-format=json",
        ]);
    if let Some(target) = target {
        command.args(["--target", target]);
    }
    if assembled {
        command.args(["--features", "checklist-difftest/assembled-3i"]);
    }
    command.arg("--");
    if strict {
        command.args(["-D", "warnings"]);
    }
    let forced = flags::forced_lints(&workspace, editions)?;
    let output = command.args(flags::force(&forced)).output()?;
    if !output.status.success() {
        let rendered_errors = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(render_error)
            .collect::<Vec<_>>()
            .join("");
        return Err(format!(
            "Clippy failed for {} ({}):\n{rendered_errors}{}",
            target.unwrap_or("host"),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(output.stdout)
}

fn render_error(line: &str) -> Option<String> {
    let event: serde_json::Value = serde_json::from_str(line).ok()?;
    let message = event.get("message")?;
    if message["level"] != "error" {
        return None;
    }
    message["rendered"].as_str().map(str::to_owned)
}

#[cfg(test)]
pub(crate) fn fixture_force_lints() -> impl Iterator<Item = &'static str> {
    static LINTS: std::sync::OnceLock<std::collections::BTreeSet<String>> =
        std::sync::OnceLock::new();
    flags::force(LINTS.get_or_init(flags::fixture_lints))
}
