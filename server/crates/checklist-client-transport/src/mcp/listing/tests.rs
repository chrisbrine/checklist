use super::*;
use crate::mcp::asset::{describe_attachment, describe_project_files};

fn tool(name: &str, fields: &[&str]) -> Value {
    let properties: serde_json::Map<String, Value> = fields
        .iter()
        .map(|field| ((*field).to_owned(), json!({"type":"string"})))
        .collect();
    json!({"name":name,"description":name,"annotations":{"readOnlyHint":false},
        "inputSchema":{"type":"object","properties":properties}})
}

/// A catalog before the deploy: `work_submit` without `sha256`, a read that still
/// publishes `command_id`, and a tool that the deploy disables.
fn before() -> Vec<Value> {
    vec![
        tool("work_submit", &["capture_id"]),
        tool("task_get", &["task_id", "command_id"]),
        tool("agent_message_send", &["body"]),
    ]
}

fn after() -> Vec<Value> {
    vec![
        tool("work_submit", &["capture_id", "sha256"]),
        tool("task_get", &["task_id"]),
    ]
}

fn names<'a>(tools: &BTreeMap<&'a str, &'a Value>) -> Vec<&'a str> {
    tools.keys().copied().collect()
}

#[test]
fn the_newest_catalog_defines_each_tool_and_an_older_service_catalog_drops_out() {
    let (old, new) = (before(), after());
    // Newest first, as the channels pass them; the older catalog was enrolled first.
    let tools = current([new.as_slice(), old.as_slice()]);
    assert_eq!(names(&tools), ["task_get", "work_submit"]);
    assert_eq!(tools["work_submit"], &new[0]);
    assert_eq!(tools["task_get"], &new[1]);
    // Before any newer discovery, the older catalog is the current one.
    assert_eq!(current([old.as_slice()]).len(), 3);
}

#[test]
fn catalogs_of_one_service_catalog_merge_whatever_their_roles_and_workspaces() {
    let mut worker = vec![
        tool("work_submit", &["capture_id", "sha256"]),
        tool("attachment_add", &["task_id", "mode"]),
    ];
    let mut reviewer = vec![
        tool("work_submit", &["capture_id", "sha256"]),
        tool("attachment_add", &["task_id", "mode"]),
        tool("review_record", &["verdict"]),
    ];
    describe_attachment(&mut worker[1], true);
    describe_attachment(&mut reviewer[1], false);
    let tools = current([worker.as_slice(), reviewer.as_slice()]);
    assert_eq!(
        names(&tools),
        ["attachment_add", "review_record", "work_submit"]
    );
    assert_eq!(tools["attachment_add"], &worker[1]);
}

#[test]
fn the_adapted_tools_are_exactly_those_that_a_broker_rewrites() {
    let probe = |name: &str| {
        let mut tool = tool(name, &["mode", "staged_upload"]);
        tool["inputSchema"]["properties"]["sources"] =
            json!({"items":{"properties":{"object_id":{"type":"string"},"columns":{}}}});
        tool["inputSchema"]["required"] = json!(["staged_upload"]);
        tool
    };
    let others = [
        "work_submit",
        "task_get",
        "attachment_read",
        "media_round_get",
    ];
    for name in WORKSPACE_ADAPTED.iter().chain(&others) {
        let mut adapted = probe(name);
        describe_attachment(&mut adapted, true);
        describe_project_files(&mut adapted, true);
        let rewritten = adapted != probe(name);
        assert_eq!(rewritten, WORKSPACE_ADAPTED.contains(name), "{name}");
    }
}

#[test]
fn a_refreshed_conversation_list_takes_current_definitions_but_its_own_adapted_tools() {
    let (old, new) = (before(), after());
    let mut own = old.clone();
    own.push(tool("attachment_add", &["task_id"]));
    let mut newer = new.clone();
    newer.push(tool("attachment_add", &["task_id", "path"]));
    let current = current([newer.as_slice()]);
    let refreshed = refreshed(&own, &current);
    assert_eq!(refreshed["work_submit"], &new[0]);
    assert_eq!(refreshed["attachment_add"], &own[3]);
    // A tool that no current catalog lists stays in the conversation's own list.
    assert_eq!(refreshed["agent_message_send"], &old[2]);
}

fn listed(tools: &[Value]) -> Listing {
    listing(&current([tools]))
}

fn to_all(tools: &[Value]) -> Offered {
    Offered::same_for_all(listed(tools))
}

fn result() -> Value {
    json!({"jsonrpc":"2.0","id":7,"result":{"isError":false,
        "content":[{"type":"text","text":"{\"connected\":true}"}],"structuredContent":{"connected":true}}})
}

#[test]
fn a_change_marks_one_reply_and_a_cancelled_reply_defers_it() {
    let mut announced = Announced::default();
    announced.listed(&json!(1), &[None], &listed(&before()));
    let mut reply = result();
    announced.mark(&mut reply, (None, false), |_| listed(&after()));
    assert!(reply.get(CATALOG_CHANGED).is_none(), "no change, no mark");
    let mut cancelled = json!({"id":2,"error":{"code":REQUEST_CANCELLED}});
    announced.mark(&mut cancelled, (None, true), |_| listed(&after()));
    assert!(cancelled.get(CATALOG_CHANGED).is_none());
    announced.mark(&mut reply, (None, false), |_| listed(&after()));
    assert_eq!(reply[CATALOG_CHANGED], true, "the next reply carries it");
    let mut again = result();
    announced.mark(&mut again, (None, true), |_| listed(&after()));
    assert!(
        again.get(CATALOG_CHANGED).is_none(),
        "one notice per change"
    );
}

#[test]
fn guidance_follows_the_list_that_each_conversation_kept() {
    let (first, second) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let mut announced = Announced::default();
    announced.listed(&json!(1), &[None], &listed(&before()));
    announced.enrolled(first);
    // A later conversation lists the refreshed catalog on the same channel.
    announced.listed(&json!(2), &[None], &listed(&after()));
    announced.enrolled(second);
    let mut reply = result();
    announced.guide(&mut reply, first, || to_all(&after()));
    let catalog = &reply["result"]["structuredContent"]["tool_catalog"];
    assert_eq!(
        catalog["changed_tools"],
        json!(["agent_message_send", "task_get", "work_submit"])
    );
    assert_eq!(catalog["next_step"], STALE_GUIDANCE);
    let text: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&text["tool_catalog"], catalog);
    let mut current = result();
    announced.guide(&mut current, second, || to_all(&after()));
    assert_eq!(current, result(), "a current list gets no guidance");
    announced.retain(|conversation| *conversation == second);
    let mut forgotten = result();
    announced.guide(&mut forgotten, first, || to_all(&after()));
    assert_eq!(forgotten, result(), "the channel list is current");
}

#[test]
fn guidance_names_own_and_removed_tools_but_not_another_conversations_grant() {
    let conversation = Uuid::from_u128(1);
    let grant = tool("review_record", &["verdict"]);
    let wider = [after(), vec![grant.clone()]].concat();
    // The conversation kept the channel's list, which another conversation's grant widens.
    let mut announced = Announced::default();
    announced.listed(&json!(1), &[None], &listed(&wider));
    announced.enrolled(conversation);
    let changed = |own: &[Value], channel: &[Value]| {
        let mut reply = result();
        let offered = || Offered {
            own: listed(own),
            channel: listed(channel),
        };
        announced.guide(&mut reply, conversation, offered);
        reply["result"]["structuredContent"]["tool_catalog"]["changed_tools"].clone()
    };
    assert_eq!(changed(&after(), &wider), Value::Null, "only another grant");
    assert_eq!(
        changed(&after(), &after()),
        json!(["review_record"]),
        "no conversation is offered it any more"
    );
    let mut newer = after();
    newer[1] = tool("task_get", &["task_id", "detail_level"]);
    newer.push(tool("task_list", &["status"]));
    assert_eq!(
        changed(&newer, &[newer.clone(), vec![grant]].concat()),
        json!(["task_get", "task_list"]),
        "its own changed and added tools"
    );
}

#[test]
fn a_dropped_list_keeps_the_declarations_of_the_list_before_it() {
    let mut announced = Announced::default();
    announced.listed(&json!(1), &[None], &listed(&before()));
    announced.listed(&json!(2), &[None, None], &listed(&after()));
    announced.reply_dropped(&json!(2));
    let mut reply = result();
    announced.guide(&mut reply, Uuid::from_u128(3), || to_all(&after()));
    assert_eq!(
        reply["result"]["structuredContent"]["tool_catalog"]["current"],
        false
    );
    // A dropped call reply leaves the lists as they were.
    announced.listed(&json!(3), &[None], &listed(&after()));
    announced.reply_dropped(&json!(4));
    let mut current = result();
    announced.guide(&mut current, Uuid::from_u128(3), || to_all(&after()));
    assert_eq!(current, result());
}

#[test]
fn an_attachment_keeps_a_non_json_text_and_skips_an_error() {
    let mut plain = result();
    plain["result"]["content"][0]["text"] = json!("Connected.");
    attach_to_result(&mut plain, "tool_catalog", json!({"current":false}));
    assert_eq!(plain["result"]["content"][0]["text"], "Connected.");
    assert_eq!(
        plain["result"]["structuredContent"]["tool_catalog"]["current"],
        false
    );
    let mut error = result();
    error["result"]["isError"] = json!(true);
    attach_to_result(&mut error, "tool_catalog", json!({}));
    assert!(
        error["result"]["structuredContent"]
            .get("tool_catalog")
            .is_none()
    );
}
