#[cfg(not(test))]
use super::{Command, ServerCommand};
#[cfg(not(test))]
use checklist_cli_host::shim::{self, Channel};
#[cfg(not(test))]
use checklist_client::commands::mcp::channel::write_frame;
use serde_json::{Value, json};
use std::io;
#[cfg(not(test))]
use std::process::ExitCode;

#[cfg(not(test))]
pub(crate) async fn run(
    server: &str,
    command: Command,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    match command {
        Command::Server {
            command: ServerCommand::Health { url },
        } => {
            checklist_client::health::check(&url).await?;
            println!("ok");
        }
        Command::Mcp { tool_timeout_secs } => {
            run_mcp(Channel::discover(server), None, tool_timeout_secs).await?;
        }
        Command::SupervisedMcp { tool_timeout_secs } => {
            run_mcp(
                Channel::supervised(server, tool_timeout_secs).await,
                Some(server),
                tool_timeout_secs,
            )
            .await?;
        }
        Command::ContainerMcp => return container_mcp(),
        #[cfg(target_os = "linux")]
        Command::ContainerHost { config } => {
            use checklist_cli_container_host::{config::Config, service, service::serving};
            let config = Config::load(&config)?;
            let issuers = config.issuers.iter().map(|issuer| issuer.name.as_str());
            let stores = serving::Stores::open(std::path::Path::new(serving::STATE_ROOT), issuers);
            service::run(config, move |channel| stores.serve(channel))?;
        }
        #[cfg(target_os = "linux")]
        Command::ContainerWorkspaceStage => checklist_cli_container_host::staging::run()?,
        #[cfg(target_os = "macos")]
        Command::MacSupervisor(mode) => {
            checklist_cli_native::mac_supervisor::run(server, mode).await?
        }
        #[cfg(target_os = "macos")]
        Command::MacWorkspaceStage => checklist_cli_native::mac_supervisor::stage_workspace()?,
        Command::Host => checklist_cli_native::run_machine_host(server).await?,
        command => return run_channel_command(server, command).await,
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(not(test))]
async fn run_channel_command(
    server: &str,
    command: Command,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let result = if let Some(mut channel) = Channel::discover(server)? {
        authorized(&mut channel, command).await?
    } else {
        fallback_command(command).await?
    };
    let output = result.get("structuredContent").unwrap_or(&result);
    write_frame(&mut tokio::io::stdout(), output).await?;
    Ok(if result["isError"] == true {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(not(test))]
async fn fallback_command(command: Command) -> io::Result<Value> {
    #[cfg(target_os = "linux")]
    if super::container_ro::available() {
        return super::container_ro::run(command).await;
    }
    let _ = command;
    Err(io::Error::other(
        "Checklist needs a verified conversation channel from its trusted machine host",
    ))
}

#[cfg(not(test))]
fn container_mcp() -> Result<ExitCode, Box<dyn std::error::Error>> {
    use checklist_cli_container_host::shim::{self as container, Reply};
    match container::run(std::path::Path::new(container::SOCKET))? {
        Reply::Admitted => Ok(ExitCode::SUCCESS),
        Reply::Refused(code) => {
            eprintln!("Checklist container host refused this channel: {code}");
            Ok(ExitCode::FAILURE)
        }
    }
}

#[cfg(not(test))]
/// `supervised_origin` is set for `mcp --supervised`, which may connect again later.
async fn run_mcp(
    channel: io::Result<Option<Channel>>,
    supervised_origin: Option<&str>,
    tool_timeout_secs: u32,
) -> io::Result<()> {
    let channel = match channel {
        Ok(channel) => channel,
        Err(error) => {
            eprintln!("Checklist broker unavailable: {error}");
            None
        }
    };
    match supervised_origin {
        Some(origin) => shim::run_supervised(channel, origin, tool_timeout_secs).await,
        None => shim::run(channel, tool_timeout_secs).await,
    }
}

#[cfg(not(test))]
async fn authorized(channel: &mut Channel, command: Command) -> io::Result<Value> {
    match command {
        Command::Connect => call(channel, 1, "service_info", json!({})).await,
        Command::Tools => exchange(channel, 1, "tools/list", json!({})).await,
        Command::Status {
            command_id,
            project_id,
        } => {
            let mut args = json!({"command_id":command_id});
            add_project(&mut args, project_id.as_deref());
            call(channel, 1, "command_status", args).await
        }
        Command::Operation {
            operation_id,
            project_id,
            wait,
        } => {
            operation(
                channel,
                1,
                &operation_id,
                project_id.as_deref(),
                check_wait(wait)?,
            )
            .await
        }
        Command::Call {
            name,
            arguments,
            wait,
        } => {
            let (args, wait) = parse_call_args(&arguments, wait)?;
            let result = call(channel, 1, &name, args.clone()).await?;
            let reply = &result["structuredContent"];
            if let (Some(seconds), Some(operation_id)) = (wait, reply["operation_id"].as_str())
                && result["isError"] != true
                && reply["command_outcome"] == "accepted"
            {
                return operation(
                    channel,
                    2,
                    operation_id,
                    args["project_id"].as_str(),
                    Some(seconds),
                )
                .await;
            }
            Ok(result)
        }
        _ => unreachable!("command is handled outside the conversation channel"),
    }
}

#[cfg(not(test))]
pub(super) fn parse_call_args(arguments: &str, wait: Option<f64>) -> io::Result<(Value, Option<f64>)> {
    let args: Value = serde_json::from_str(arguments)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| io::Error::other("expected a JSON arguments object"))?;
    Ok((args, check_wait(wait)?))
}

pub(super) fn check_wait(seconds: Option<f64>) -> io::Result<Option<f64>> {
    if seconds.is_some_and(|seconds| !seconds.is_finite() || seconds < 0.0) {
        return Err(io::Error::other(
            "wait must be a finite nonnegative number of seconds",
        ));
    }
    Ok(seconds.map(|seconds| seconds.min(45.0)))
}

#[cfg(not(test))]
async fn operation(
    channel: &mut Channel,
    id: u64,
    operation: &str,
    project: Option<&str>,
    wait: Option<f64>,
) -> io::Result<Value> {
    let (name, args) = operation_request(operation, project, wait);
    call(channel, id, name, args).await
}

pub(super) fn operation_request(
    operation: &str,
    project: Option<&str>,
    wait: Option<f64>,
) -> (&'static str, Value) {
    let mut args = json!({"operation_id":operation});
    add_project(&mut args, project);
    let name = if let Some(seconds) = wait {
        args["timeout_seconds"] = json!(seconds);
        "operation_wait"
    } else {
        "operation_get"
    };
    (name, args)
}

pub(super) fn add_project(args: &mut Value, project: Option<&str>) {
    if let Some(project) = project {
        args["project_id"] = json!(project);
    }
}

#[cfg(not(test))]
async fn call(channel: &mut Channel, id: u64, name: &str, args: Value) -> io::Result<Value> {
    exchange(
        channel,
        id,
        "tools/call",
        json!({"name":name,"arguments":args}),
    )
    .await
}

#[cfg(not(test))]
async fn exchange(
    channel: &mut Channel,
    id: u64,
    method: &str,
    params: Value,
) -> io::Result<Value> {
    let mut reply = channel
        .exchange(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
        .await?;
    if let Some(result) = reply.get_mut("result") {
        return Ok(result.take());
    }
    Err(io::Error::other("Checklist returned an MCP protocol error"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_read_omits_wait_fields_and_preserves_scope() {
        for project in [None, Some("project")] {
            let (name, args) = operation_request("operation", project, None);
            assert_eq!(name, "operation_get");
            let mut expected = json!({"operation_id":"operation"});
            add_project(&mut expected, project);
            assert_eq!(args, expected);
        }
    }

    #[test]
    fn operation_wait_uses_mcp_timeout_for_every_bounded_duration() {
        for (input, expected) in [(0.0, 0.0), (0.25, 0.25), (45.0, 45.0), (90.0, 45.0)] {
            for project in [None, Some("project")] {
                let wait = check_wait(Some(input)).unwrap();
                let (name, args) = operation_request("operation", project, wait);
                assert_eq!(name, "operation_wait");
                let mut expected = json!({
                    "operation_id":"operation", "timeout_seconds":expected
                });
                add_project(&mut expected, project);
                assert_eq!(args, expected);
            }
        }
    }

    #[test]
    fn wait_refuses_negative_and_nonfinite_durations() {
        assert_eq!(check_wait(None).unwrap(), None);
        for seconds in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(check_wait(Some(seconds)).is_err());
        }
    }
}
