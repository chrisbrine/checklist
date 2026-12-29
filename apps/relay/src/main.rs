//! Native operator client. The Linux broker owns authentication and MCP admission.
use std::process::{Command, ExitCode, Stdio};

const HELP: &str = "checklist-relay --web [HTTPS_HOST]
checklist-relay WORKSPACE version | connect | tools | call TOOL [JSON]

WORKSPACE is a folder name under /workspaces in the agent container.
Queries use the broker's read-only channel. Agents use the provider MCP connection.
Optional overrides: CHECKLIST_RELAY_CONTAINER, CHECKLIST_RELAY_QUERIES,
CHECKLIST_RELAY_WEB_HOST, and (on Windows) CHECKLIST_WSL_DISTRO.";
const CONTAINER: &str = "t3code";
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
    launch_with(args, cfg!(windows), |key| std::env::var(key).ok())
}

fn launch_with(
    args: &[String],
    windows: bool,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Command, &'static str> {
    match args {
        [verb] if verb == "--web" => {
            let host = env("CHECKLIST_RELAY_WEB_HOST").unwrap_or_else(|| WEB.into());
            browser_for_os(&host, windows)
        }
        [verb, host] if verb == "--web" => browser_for_os(host, windows),
        [slug, query @ ..] if component(slug) => read_with(slug, query, windows, &env),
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

fn valid_queries_dir(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    !rest.is_empty()
        && path.len() <= 1024
        && rest
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | "..") && component(segment))
}

fn valid_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .split('.')
            .all(|s| component(s) && s.len() <= 63 && !s.ends_with('-') && !s.contains('_'))
}

fn read_with(
    slug: &str,
    query: &[String],
    windows: bool,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<Command, &'static str> {
    let container = env("CHECKLIST_RELAY_CONTAINER").unwrap_or_else(|| CONTAINER.into());
    if !component(&container) {
        return Err("Invalid container name.");
    }
    let queries = env("CHECKLIST_RELAY_QUERIES").unwrap_or_else(|| QUERIES.into());
    if !valid_queries_dir(&queries) {
        return Err("Invalid queries directory.");
    }
    let mut command = docker_for_os(windows, env)?;
    command.args([
        "exec",
        "--user",
        "1000:1000",
        "--workdir",
        &format!("/workspaces/{slug}"),
        &container,
        &format!("{queries}/{slug}"),
    ]);
    append_query(&mut command, query)?;
    Ok(command)
}

fn append_query(command: &mut Command, query: &[String]) -> Result<(), &'static str> {
    match query {
        [verb] if verb == "version" => {
            command.arg("--version");
            Ok(())
        }
        [verb] if matches!(verb.as_str(), "connect" | "tools") => {
            command.args(query);
            Ok(())
        }
        [verb, tool, rest @ ..] if verb == "call" && component(tool) && rest.len() <= 1 => {
            if rest
                .first()
                .is_some_and(|value| !value.trim_start().starts_with('{'))
            {
                return Err("Tool arguments must be a JSON object.");
            }
            command.args(query);
            Ok(())
        }
        _ => Err("Expected a read-only command."),
    }
}

fn docker_for_os(
    windows: bool,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<Command, &'static str> {
    if windows {
        let distro = env("CHECKLIST_WSL_DISTRO").unwrap_or_else(|| "Ubuntu".into());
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

fn browser_for_os(host: &str, windows: bool) -> Result<Command, &'static str> {
    if !valid_hostname(host) {
        return Err("Expected an HTTPS hostname.");
    }
    let url = format!("https://{host}/");
    if windows {
        let mut open = Command::new("powershell.exe");
        open.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("$ErrorActionPreference='Stop'; Start-Process -FilePath '{url}'"),
        ]);
        Ok(open)
    } else {
        let mut open = Command::new("xdg-open");
        open.arg(url);
        Ok(open)
    }
}

#[cfg(test)]
mod tests;
