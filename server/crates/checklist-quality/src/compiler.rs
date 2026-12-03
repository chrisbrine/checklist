use std::path::Path;
use std::process::Command;

use crate::Result;

const LINTS: &[&str] = &[
    "unused",
    "dead_code",
    "unreachable_code",
    "unreachable_pub",
    "unfulfilled_lint_expectations",
    "clippy::allow_attributes",
    "clippy::allow_attributes_without_reason",
    "clippy::too_many_lines",
    "clippy::cognitive_complexity",
    "clippy::too_many_arguments",
    "clippy::excessive_nesting",
];

pub(crate) fn collect(
    root: &Path,
    target: Option<&str>,
    assembled: bool,
    strict: bool,
) -> Result<Vec<u8>> {
    let workspace = root.join("server");
    let mut command = Command::new("cargo");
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
    let output = command
        .args(LINTS.iter().flat_map(|lint| ["--force-warn", lint]))
        .output()?;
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
