use super::super::{rpc_error, tool_error, unknown_outcome};
use super::{
    FRAME_WRITE_BUDGET, LiveBinding, broker_deadline, cancel_request, cancelled, decode_frame,
    dispatch_acknowledgment, read_frame, request_timeout, requested_write_id, write_frame,
};
use crate::commands::{Enrollment, Error, FRAME_BYTES, Machine};
use checklist_client_transport::frames::while_shim_idle;
use checklist_client_transport::mcp::setup_result;
use checklist_domain::identity::WorkspaceSetup;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::io;
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    time::{Instant, timeout, timeout_at},
};
use uuid::Uuid;

const SETUP_STATUS: &str =
    "Read limited Checklist status for a verified workspace awaiting project creation.";

fn setup_tools() -> Value {
    json!({"tools":[{
        "name":"service_info","description":SETUP_STATUS,
        "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
        "annotations":{"readOnlyHint":true,"openWorldHint":false}
    },{
        "name":"project_create",
        "description":"Create a Checklist project for this verified native conversation's own folder and connect this worker atomically. root_path, if supplied, must equal that folder. Continue setup through the full tool set after success.",
        "inputSchema":{"type":"object","additionalProperties":false,"required":["command_id","name"],
            "properties":{
                "command_id":{"type":"string","format":"uuid","maxLength":100},
                "name":{"type":"string","maxLength":200},"key_prefix":{"type":"string","maxLength":12},
                "root_path":{"type":"string","maxLength":4000},"icon":{"type":"string","maxLength":4000},
                "accent":{"type":"string","maxLength":4000}
            }},
        "annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}
    }]})
}

pub(super) async fn serve_setup(
    machine: &Machine,
    setup: &WorkspaceSetup,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> io::Result<Option<Enrollment>> {
    while let Some(frame) = read_frame(reader, FRAME_BYTES).await? {
        let request = decode_frame(&frame)?;
        if request == cancel_request(&request["cancel_request_id"]) {
            continue;
        }
        let id = request["id"].clone();
        let Some(deadline) = broker_deadline(&request) else {
            timeout(
                FRAME_WRITE_BUDGET,
                write_frame(writer, &request_timeout(id, requested_write_id(&request))),
            )
            .await??;
            continue;
        };
        let params = &request["params"];
        let response = if request["method"] == "tools/call" && params["name"] == "project_create" {
            let call = ProjectCall {
                id,
                arguments: &params["arguments"],
                deadline,
            };
            let Some(response) =
                create_project(machine, setup, reader, writer, check, call).await?
            else {
                return Ok(None);
            };
            response
        } else {
            (setup_response(request["method"].as_str(), params, id), None)
        };
        let (response, enrolled) = response;
        timeout(FRAME_WRITE_BUDGET, write_frame(writer, &response)).await??;
        if enrolled.is_some() {
            return Ok(enrolled);
        }
    }
    Ok(None)
}

fn setup_response(method: Option<&str>, params: &Value, id: Value) -> Value {
    let status = json!({
        "connected": false, "state": "project_setup_required", "native_context_verified": true,
        "server_contract": {"server_version": env!("CARGO_PKG_VERSION"), "mcp_protocol": crate::commands::mcp::PROTOCOL},
        "worker_skill_check": "Run `python3 /workspaces/checklist/script/install_skill.py --status` inside this workspace container (any folder) to inspect per-host skill availability and drift."
    });
    let success = |result| json!({"jsonrpc":"2.0","id":id,"result":result});
    match (method, params["name"].as_str()) {
        (Some("tools/list"), _) => success(setup_tools()),
        (Some("resources/list"), _) => success(json!({"resources":[{
            "uri":"checklist://service/status","name":"Checklist connection status","mimeType":"application/json"
        }]})),
        (Some("resources/read"), _) if params["uri"] == "checklist://service/status" => success(
            json!({"contents":[{"uri":params["uri"],"mimeType":"application/json","text":status.to_string()}]}),
        ),
        (Some("tools/call"), Some("service_info")) => success(setup_result(status)),
        (Some("tools/call"), _) => tool_error(
            id.clone(),
            "PROJECT_SETUP_REQUIRED",
            "Create this verified workspace's project first.",
            None,
        ),
        _ => rpc_error(id.clone(), -32002, SETUP_STATUS),
    }
}

struct ProjectCall<'a> {
    id: Value,
    arguments: &'a Value,
    deadline: Instant,
}

type SetupReply = (Value, Option<Enrollment>);

async fn create_project(
    machine: &Machine,
    setup: &WorkspaceSetup,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    call: ProjectCall<'_>,
) -> io::Result<Option<SetupReply>> {
    let ProjectCall {
        id,
        arguments,
        deadline,
    } = call;
    if let Some(root) = arguments.get("root_path")
        && root.as_str() != Some(setup.workspace_path.as_str())
    {
        let reply = tool_error(
            id,
            "WORKSPACE_MISMATCH",
            "Use this conversation's verified workspace.",
            None,
        );
        return Ok(Some((reply, None)));
    }
    let Some(command) = arguments["command_id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .filter(|id| !id.is_nil())
    else {
        let reply = tool_error(
            id,
            "INVALID_INPUT",
            "Project setup requires a command_id UUID.",
            None,
        );
        return Ok(Some((reply, None)));
    };
    timeout_at(
        deadline,
        write_frame(writer, &json!({"id":id,"dispatch_command_id":command})),
    )
    .await??;
    let control = match timeout_at(deadline, read_frame(reader, FRAME_BYTES)).await {
        Ok(Ok(Some(frame))) => decode_frame(&frame)?,
        Ok(Err(error)) => return Err(error),
        _ => return Ok(None),
    };
    if control == cancel_request(&id) {
        return Ok(Some((cancelled(id), None)));
    }
    if control != dispatch_acknowledgment(&id, Some(command)) {
        return Err(io::Error::other("invalid Checklist setup acknowledgment"));
    }
    let call = ProjectCall {
        id,
        arguments,
        deadline,
    };
    finish_project(machine, setup, reader, check, call, command).await
}

async fn finish_project(
    machine: &Machine,
    setup: &WorkspaceSetup,
    reader: &mut (impl AsyncBufRead + Unpin),
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    call: ProjectCall<'_>,
    command: Uuid,
) -> io::Result<Option<SetupReply>> {
    let ProjectCall {
        id,
        arguments,
        deadline,
    } = call;
    let created = timeout_at(
        deadline,
        while_shim_idle(
            reader,
            machine.create_first_project(setup, arguments, command, check, deadline),
        ),
    )
    .await;
    let reply = match created {
        Ok(Some(result)) => Ok(result),
        Ok(None) => return Ok(None),
        Err(expired) => Err(expired),
    };
    if check.lost {
        return Ok(None);
    }
    Ok(Some(project_reply(id, command, reply)))
}

fn project_reply(
    id: Value,
    command: Uuid,
    created: Result<Result<(Value, Enrollment), Error>, tokio::time::error::Elapsed>,
) -> SetupReply {
    match created {
        Ok(Ok((project, enrollment))) => {
            let result =
                setup_result(json!({"data":project,"command_id":command,"connected":true}));
            (
                json!({"jsonrpc":"2.0","id":id,"result":result}),
                Some(enrollment),
            )
        }
        Ok(Err(Error::Http(StatusCode::BAD_REQUEST) | Error::Invalid(_))) => {
            let reply = tool_error(
                id,
                "INVALID_INPUT",
                "Invalid first-project arguments.",
                None,
            );
            (reply, None)
        }
        Ok(Err(Error::Http(
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED | StatusCode::CONFLICT,
        ))) => {
            let reply = tool_error(
                id,
                "PROJECT_SETUP_REFUSED",
                "Checklist refused this workspace setup.",
                None,
            );
            (reply, None)
        }
        _ => (unknown_outcome(id, command), None),
    }
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> super::BrokerIo<'_, R, W> {
    pub(super) async fn enroll(
        &mut self,
        machine: &mut Machine,
        binding: &crate::commands::BrokerBinding,
        options: &super::ChannelOptions<'_>,
        verify: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    ) -> io::Result<Option<Enrollment>> {
        let mut check = LiveBinding::new(None, verify);
        let Some(enrollment) =
            while_shim_idle(self.reader, machine.enroll(binding, &mut check)).await
        else {
            return Ok(None);
        };
        if check.lost {
            return Ok(None);
        }
        match (enrollment, options.verified_workspace) {
            (Ok(enrollment), _) => {
                self.reply(&json!({"ready":true})).await?;
                Ok(Some(enrollment))
            }
            (Err(Error::Http(StatusCode::FORBIDDEN)), Some(workspace_path)) => {
                let setup = WorkspaceSetup {
                    binding: binding.clone(),
                    workspace_path: workspace_path.into(),
                };
                self.enter_setup(machine, &setup, &mut check).await
            }
            (Err(error), _) => Err(io::Error::other(error)),
        }
    }

    async fn enter_setup(
        &mut self,
        machine: &Machine,
        setup: &WorkspaceSetup,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> io::Result<Option<Enrollment>> {
        let Some(current) =
            while_shim_idle(self.reader, check.send(machine.check_project_setup(setup))).await
        else {
            return Ok(None);
        };
        current.map_err(io::Error::other)?;
        self.reply(&json!({"ready":true})).await?;
        serve_setup(machine, setup, self.reader, self.writer, check).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_tool_errors_carry_write_outcome_and_recovery() {
        let cmd = Uuid::new_v4();
        let cases = [
            (
                setup_response(
                    Some("tools/call"),
                    &json!({"name": "task_list", "arguments": {}}),
                    json!(1),
                ),
                "PROJECT_SETUP_REQUIRED",
                "rejected_before_execution",
                "new_intent_after_change",
                "service_info",
            ),
            (
                project_reply(json!(2), cmd, Ok(Err(Error::Invalid("bad")))).0,
                "INVALID_INPUT",
                "rejected_before_execution",
                "new_intent_after_change",
                "service_info",
            ),
            (
                project_reply(json!(3), cmd, Ok(Err(Error::Http(StatusCode::FORBIDDEN)))).0,
                "PROJECT_SETUP_REFUSED",
                "rejected_before_execution",
                "do_not_retry",
                "service_info",
            ),
            (
                project_reply(json!(4), cmd, Ok(Err(Error::Network))).0,
                "COMMAND_OUTCOME_UNKNOWN",
                "unknown",
                "reconcile_original_intent",
                "command_status",
            ),
            (
                tool_error(json!(5), "WORKSPACE_MISMATCH", "wrong workspace", None),
                "WORKSPACE_MISMATCH",
                "rejected_before_execution",
                "new_intent_after_change",
                "service_info",
            ),
        ];
        for (reply, code, outcome, policy, tool) in cases {
            let sc = &reply["result"]["structuredContent"];
            assert_eq!(sc["error"]["code"], code);
            assert_eq!(sc["write_outcome"], outcome);
            assert_eq!(sc["recovery"]["code"], code);
            assert_eq!(sc["recovery"]["retry"]["intent_policy"], policy);
            assert_eq!(sc["recovery"]["next_action"]["tool"], tool);
        }
    }

    #[test]
    fn setup_service_info_exposes_server_contract_and_skill_check() {
        let info = setup_response(
            Some("tools/call"),
            &json!({"name": "service_info"}),
            json!(6),
        );
        let sc = &info["result"]["structuredContent"];
        assert_eq!(
            sc["server_contract"]["server_version"],
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(
            sc["server_contract"]["mcp_protocol"],
            crate::commands::mcp::PROTOCOL
        );
        assert!(
            sc["worker_skill_check"]
                .as_str()
                .unwrap()
                .contains("`python3 /workspaces/checklist/script/install_skill.py --status`")
        );
    }
}
