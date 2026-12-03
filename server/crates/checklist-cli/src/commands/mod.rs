use checklist_cli_host::shim::{self, Channel};
use checklist_client::commands::mcp::channel::write_frame;
use clap::Subcommand;
use serde_json::{Value, json};
use std::{io, process::ExitCode};

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Inspect a Checklist server.
    Server {
        #[command(subcommand)]
        command: ServerCommand,
    },
    /// Open the trusted conversation connection and read its status.
    Connect,
    /// List the tools available to the verified conversation.
    Tools,
    /// Call a tool using the trusted conversation channel.
    Call {
        name: String,
        #[arg(default_value = "{}")]
        arguments: String,
        /// Observe the operation after an accepted reply. Defaults to 45 seconds.
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "45")]
        wait: Option<f64>,
    },
    /// Look up the receipt for a previously submitted command.
    #[command(name = "command-status")]
    Status {
        command_id: String,
        #[arg(long)]
        project_id: Option<String>,
    },
    /// Inspect a durable operation without starting work.
    Operation {
        operation_id: String,
        #[arg(long)]
        project_id: Option<String>,
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "45")]
        wait: Option<f64>,
    },
    /// Serve MCP over standard input and output.
    Mcp {
        /// Match the MCP caller's per-tool timeout, in seconds.
        #[arg(long, default_value_t = shim::DEFAULT_TIMEOUT, value_parser = clap::value_parser!(u32).range(2..))]
        tool_timeout_secs: u32,
    },
    /// Run a provisioned machine host under its trusted supervisor.
    Host,
}

#[derive(Subcommand)]
pub(crate) enum ServerCommand {
    /// Check whether the server process is up.
    Health {
        /// The server's base URL.
        #[arg(long)]
        url: String,
    },
}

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
            let channel = match Channel::discover(server) {
                Ok(channel) => channel,
                Err(error) => {
                    eprintln!("Checklist broker unavailable: {error}");
                    None
                }
            };
            shim::run(channel, tool_timeout_secs).await?;
        }
        Command::Host => checklist_cli_native::run_machine_host(server).await?,
        command => {
            let mut channel = Channel::discover(server)?.ok_or_else(|| {
                io::Error::other(
                    "Checklist needs a verified conversation channel from its trusted machine host",
                )
            })?;
            let result = authorized(&mut channel, command).await?;
            let output = result.get("structuredContent").unwrap_or(&result);
            write_frame(&mut tokio::io::stdout(), output).await?;
            if result["isError"] == true {
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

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
            let args: Value = serde_json::from_str(&arguments)
                .ok()
                .filter(Value::is_object)
                .ok_or_else(|| io::Error::other("expected a JSON arguments object"))?;
            let wait = check_wait(wait)?;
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

fn check_wait(seconds: Option<f64>) -> io::Result<Option<f64>> {
    if seconds.is_some_and(|seconds| !seconds.is_finite() || seconds < 0.0) {
        return Err(io::Error::other(
            "wait must be a finite nonnegative number of seconds",
        ));
    }
    Ok(seconds.map(|seconds| seconds.min(45.0)))
}

async fn operation(
    channel: &mut Channel,
    id: u64,
    operation: &str,
    project: Option<&str>,
    wait: Option<f64>,
) -> io::Result<Value> {
    let mut args = json!({"operation_id":operation});
    add_project(&mut args, project);
    let name = if let Some(seconds) = wait {
        args["wait_seconds"] = json!(seconds);
        "operation_wait"
    } else {
        "operation_get"
    };
    call(channel, id, name, args).await
}

fn add_project(args: &mut Value, project: Option<&str>) {
    if let Some(project) = project {
        args["project_id"] = json!(project);
    }
}

async fn call(channel: &mut Channel, id: u64, name: &str, args: Value) -> io::Result<Value> {
    exchange(
        channel,
        id,
        "tools/call",
        json!({"name":name,"arguments":args}),
    )
    .await
}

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
