use super::{Mcp, Tool, channel::LiveBinding};
use crate::commands::{Error, validate_name};
use serde_json::{Value, json};
use std::collections::HashSet;
use tokio::time::Instant;

const MAX_TOOLS: usize = 512;
const MAX_PAGES: usize = 16;
const COMMAND_ID_HELP: &str =
    "Omit for a new command; reuse the original ID only to retry identical input.";

pub(super) async fn tool_definitions(
    mcp: &mut Mcp,
    deadline: Instant,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>>,
) -> Result<Vec<Value>, Error> {
    let mut definitions = Vec::new();
    let mut params = json!({});
    for _ in 0..MAX_PAGES {
        let mut reply = mcp
            .catalog_page(&json!("checklist-catalog"), &params, Some(deadline), check)
            .await?;
        let Some(page) = reply["result"]["tools"].as_array_mut() else {
            return Err(Error::Protocol("server did not supply a tool catalog"));
        };
        if definitions.len() + page.len() > MAX_TOOLS {
            break;
        }
        definitions.append(page);
        let Some(cursor) = reply["result"]["nextCursor"].as_str() else {
            return Ok(definitions);
        };
        params["cursor"] = json!(cursor);
    }
    Err(Error::Protocol("invalid tool catalog pagination"))
}

impl Mcp {
    pub(super) async fn tool_spec(
        &mut self,
        name: &str,
        deadline: Option<Instant>,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>>,
    ) -> Result<Option<Tool>, Error> {
        find_tool_spec(self, name, deadline, check).await
    }

    pub(super) async fn catalog_page(
        &mut self,
        id: &Value,
        params: &Value,
        deadline: Option<Instant>,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>>,
    ) -> Result<Value, Error> {
        load_catalog_page(self, id, params, deadline, check).await
    }
}

async fn find_tool_spec(
    mcp: &mut Mcp,
    name: &str,
    deadline: Option<Instant>,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>>,
) -> Result<Option<Tool>, Error> {
    if let Some(read) = mcp.catalog.get(name) {
        return Ok(Some(*read));
    }
    let mut params = json!({});
    let mut cursors = HashSet::new();
    for _ in 0..MAX_PAGES {
        let reply = mcp
            .catalog_page(&json!("checklist-catalog"), &params, deadline, check)
            .await?;
        if let Some(read) = mcp.catalog.get(name) {
            return Ok(Some(*read));
        }
        if reply.get("error").is_some() {
            return Err(Error::Protocol("server did not supply a tool catalog"));
        }
        let Some(cursor) = reply["result"]["nextCursor"].as_str() else {
            return Ok(None);
        };
        if cursor.is_empty() || cursor.len() > 4096 || !cursors.insert(cursor.to_owned()) {
            break;
        }
        params["cursor"] = json!(cursor);
    }
    Err(Error::Protocol("invalid tool catalog pagination"))
}

async fn load_catalog_page(
    mcp: &mut Mcp,
    id: &Value,
    params: &Value,
    deadline: Option<Instant>,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>>,
) -> Result<Value, Error> {
    let mut reply = mcp.http(id, "tools/list", params, deadline, check).await?;
    let project = reply["result"]["_meta"]["checklist/workspace-project"]
        .as_str()
        .filter(|id| checklist_domain::identity::identifier_valid(id))
        .map(str::to_owned);
    let Some(tools) = reply["result"]["tools"].as_array_mut() else {
        return Ok(reply);
    };
    if tools.len() > MAX_TOOLS {
        return Err(Error::Protocol("tool catalog exceeds the limit"));
    }
    if params.get("cursor").is_none() {
        mcp.catalog.clear();
        mcp.bound_project = project;
    }
    let has_source = check.source.is_some();
    for tool in tools {
        record_catalog_tool(mcp, tool, has_source)?;
    }
    Ok(reply)
}

fn record_catalog_tool(mcp: &mut Mcp, tool: &mut Value, has_source: bool) -> Result<(), Error> {
    let name = tool["name"]
        .as_str()
        .ok_or(Error::Protocol("invalid catalog entry"))?;
    validate_name(name)?;
    if mcp.catalog.len() == MAX_TOOLS && !mcp.catalog.contains_key(name) {
        return Err(Error::Protocol("tool catalog exceeds the limit"));
    }
    let read_only = tool["annotations"]["readOnlyHint"] == true;
    let id_in_arguments = tool["inputSchema"]["properties"]
        .get("command_id")
        .is_some();
    mcp.catalog.insert(
        name.to_owned(),
        Tool {
            read_only,
            id_in_arguments,
        },
    );
    checklist_client_transport::mcp::asset::describe_attachment(tool, has_source);
    checklist_client_transport::mcp::asset::describe_project_files(tool, has_source);
    if id_in_arguments && !read_only {
        describe_command_id(tool);
    }
    Ok(())
}

fn describe_command_id(tool: &mut Value) {
    let schema = &mut tool["inputSchema"];
    if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|field| field != "command_id");
    }
    if let Some(field) = schema["properties"]["command_id"].as_object_mut() {
        field.insert("description".into(), COMMAND_ID_HELP.into());
    }
}
