//! Native operator client. The Linux broker owns authentication and MCP admission.
use std::process::{Command, ExitCode, Stdio};

const HELP: &str = "checklist-relay --web [HTTPS_HOST]
checklist-relay WORKSPACE version | connect | tools | call TOOL [JSON]

WORKSPACE is a folder name under /workspaces in the agent container.
Queries use the broker's read-only channel. Agents use the provider MCP connection.
On Windows, CHECKLIST_WSL_DISTRO selects the distribution (default Ubuntu).";
const QUERIES: &str = "/shared/run/checklist-relay/current/queries";
const WEB: &str = "checklist-web.nalgrove.home.arpa";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let mut command = match launch(&args) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}\n{HELP}");
            return ExitCode::from(2);
        }
    };
    match command.stdin(Stdio::null()).status() {
        Ok(status) => ExitCode::from(status.code().and_then(|n| n.try_into().ok()).unwrap_or(1)),
        Err(error) => {
            eprintln!(
                "Could not start {}: {error}",
                command.get_program().to_string_lossy()
            );
            ExitCode::FAILURE
        }
    }
}

fn launch(args: &[String]) -> Result<Command, &'static str> {
    match args {
        [verb] if verb == "--web" => browser(WEB),
        [verb, host] if verb == "--web" => browser(host),
        [slug, query @ ..] if component(slug) => read(slug, query),
        _ => Err("Expected a single workspace folder name."),
    }
}

fn component(name: &str) -> bool {
    name.len() <= 255
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn read(slug: &str, query: &[String]) -> Result<Command, &'static str> {
    let mut command = docker()?;
    command.args([
        "exec",
        "--user",
        "1000:1000",
        "--workdir",
        &format!("/workspaces/{slug}"),
        "t3code",
        &format!("{QUERIES}/{slug}"),
    ]);
    match query {
        [verb] if verb == "version" => command.arg("--version"),
        [verb] if matches!(verb.as_str(), "connect" | "tools") => command.args(query),
        [verb, tool, rest @ ..] if verb == "call" && component(tool) && rest.len() <= 1 => {
            if rest
                .first()
                .is_some_and(|value| !value.trim_start().starts_with('{'))
            {
                return Err("Tool arguments must be a JSON object.");
            }
            command.args(query)
        }
        _ => return Err("Expected a read-only command."),
    };
    Ok(command)
}

fn docker() -> Result<Command, &'static str> {
    if cfg!(windows) {
        let distro = std::env::var("CHECKLIST_WSL_DISTRO").unwrap_or_else(|_| "Ubuntu".into());
        if !component(&distro) {
            return Err("Invalid WSL distribution name.");
        }
        let mut command = Command::new("wsl.exe");
        command.args(["--distribution", &distro, "--exec", "/usr/bin/docker"]);
        Ok(command)
    } else {
        Ok(Command::new("/usr/bin/docker"))
    }
}

fn browser(host: &str) -> Result<Command, &'static str> {
    if !host
        .split('.')
        .all(|s| component(s) && s.len() <= 63 && !s.ends_with('-') && !s.contains('_'))
    {
        return Err("Expected an HTTPS hostname.");
    }
    let mut command = if cfg!(windows) {
        let mut open = Command::new("rundll32.exe");
        open.arg("url.dll,FileProtocolHandler");
        open
    } else {
        Command::new("xdg-open")
    };
    command.arg(format!("https://{host}/"));
    Ok(command)
}

#[cfg(test)]
mod tests;
