//! `session_inbox` publishes `attempt_id`, `cursor` and `limit`. Each one must
//! change the read the way CL-598's handler promises, not only be accepted:
//! `attempt_id` keeps the deliveries addressed to that attempt, `limit` sizes
//! a page and refuses a value that is not a whole number of at least 0, and
//! `cursor` continues the page it was issued for and refuses any other.

use super::*;

pub(super) async fn check(mcp: &Mcp<'_>, sender: &str) {
    let claimed = super::live::claim(mcp).await;
    let attempt = claimed["attempt_id"].as_str().unwrap();
    let task = claimed["task_id"].as_str().unwrap();
    let mut held = BTreeSet::new();
    for body in ["First note for the holder", "Second note for the holder"] {
        held.insert(send(mcp, sender, json!({"task_id":task,"body":body})).await);
    }
    let direct = json!({"task_id":TICKET,"body":"A note for the session",
        "recipient":{"kind":"session","session_id":WORKER}});
    let session_note = send(mcp, sender, direct).await;
    let mut all = held.clone();
    all.insert(session_note);
    assert_eq!(messages(&inbox(mcp, json!({})).await), all);
    attempts(mcp, attempt, &held).await;
    limits(mcp).await;
    cursors(mcp, attempt, &all).await;
}

async fn attempts(mcp: &Mcp<'_>, attempt: &str, held: &BTreeSet<String>) {
    let own = inbox(mcp, json!({"attempt_id":attempt})).await;
    assert_eq!(&messages(&own), held, "attempt_id selects its deliveries: {own}");
    let other = inbox(mcp, json!({"attempt_id":Uuid::new_v4()})).await;
    assert!(messages(&other).is_empty(), "another attempt has none: {other}");
}

async fn limits(mcp: &Mcp<'_>) {
    let page = inbox(mcp, json!({"limit":1})).await;
    assert_eq!(messages(&page).len(), 1, "{page}");
    assert_eq!(page["has_more"], true, "{page}");
    assert!(page["next_cursor"].is_string(), "{page}");
    let refused = mcp.read("session_inbox", json!({"limit":1.5})).await;
    assert_eq!(refused["error"]["code"], "INVALID_INPUT", "{refused}");
    assert_eq!(refused["error"]["details"]["field"], "limit", "{refused}");
}

async fn cursors(mcp: &Mcp<'_>, attempt: &str, all: &BTreeSet<String>) {
    let mut seen = BTreeSet::new();
    let mut args = json!({"limit":1});
    loop {
        let page = inbox(mcp, args.clone()).await;
        let ids = messages(&page);
        assert_eq!(ids.len(), 1, "{page}");
        assert!(seen.is_disjoint(&ids), "a cursor continues past its page: {page}");
        seen.extend(ids);
        let Some(next) = page["next_cursor"].as_str() else {
            break;
        };
        args["cursor"] = json!(next);
    }
    assert_eq!(&seen, all);
    let attempt_page = inbox(mcp, json!({"attempt_id":attempt,"limit":1})).await;
    let bound = attempt_page["next_cursor"].clone();
    assert!(bound.is_string(), "{attempt_page}");
    for cursor in [bound, json!("not-a-cursor")] {
        let refused = mcp.read("session_inbox", json!({"cursor":cursor})).await;
        assert_eq!(refused["error"]["code"], "CURSOR_RESET", "{refused}");
    }
}

async fn send(mcp: &Mcp<'_>, sender: &str, args: Value) -> String {
    let sent = mcp
        .fixture
        .admitted_call(sender, "message_send", mcp.input("message_send", args), (JSON, ""))
        .await
        .0;
    assert_eq!(sent["command_outcome"], "succeeded", "{sent}");
    sent["data"]["id"].as_str().unwrap().to_owned()
}

async fn inbox(mcp: &Mcp<'_>, args: Value) -> Value {
    let reply = mcp.read("session_inbox", args).await;
    assert!(reply["error"].is_null(), "{reply}");
    reply
}

fn messages(reply: &Value) -> BTreeSet<String> {
    reply["deliveries"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"))
        .iter()
        .map(|delivery| delivery["message"]["id"].as_str().unwrap().to_owned())
        .collect()
}
