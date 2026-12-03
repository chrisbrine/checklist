use serde_json::{Value, json};
use uuid::Uuid;

const MAX_CONTENT: usize = 128 * 1024;
const MAX_FRAME: usize = 256 * 1024;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Peer {
    pub(crate) pid: u32,
    pub(crate) uid: u32,
    pub(crate) started_at: u64,
}

pub(crate) enum Frame {
    Status(&'static str),
    Reply(String),
}

pub(crate) fn envelope(content: &str, message: Uuid, reply_address: &str) -> Option<Vec<u8>> {
    let path = reply_address.strip_prefix("uds:")?;
    if !path.starts_with('/')
        || path.len() > 103
        || path.split('/').any(|part| part == "..")
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
        || content.trim().is_empty()
        || content.len() > MAX_CONTENT
        || content
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
        || message.is_nil()
    {
        return None;
    }
    let escaped = content
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let wrapped = format!(
        "<cross-session-message from=\"{reply_address}\" from-name=\"Checklist\" from-mode=\"prompting\">\n{escaped}\n</cross-session-message>"
    );
    let mut data = serde_json::to_vec(&json!({
        "type":"user","from":reply_address,"msg_id":message,"uuid":Uuid::new_v4(),
        "priority":"next","message":{"role":"user","content":wrapped},
    }))
    .ok()?;
    data.push(b'\n');
    (data.len() <= MAX_FRAME).then_some(data)
}

pub(crate) fn decode(
    input: &[u8],
    expected: Peer,
    actual: Peer,
    message: Uuid,
    reply_allowed: bool,
) -> Option<Frame> {
    if expected != actual
        || actual.pid <= 1
        || actual.started_at == 0
        || input.len() > MAX_FRAME
        || message.is_nil()
    {
        return None;
    }
    // One native newline-delimited object. Multiple messages are ambiguous.
    let line = input.strip_suffix(b"\n")?;
    if line.contains(&b'\n') {
        return None;
    }
    let object: Value = serde_json::from_slice(line).ok()?;
    if object["type"] == "control" && object["action"] == "peer_message_status" {
        if object["orig_msg_id"].as_str() != Some(&message.to_string()) {
            return None;
        }
        let status = match object["status"].as_str()? {
            "held" => "held",
            "refused" => "refused",
            "expired" => "expired",
            _ => return None,
        };
        return Some(Frame::Status(status));
    }
    if !reply_allowed || object["type"] != "user" {
        return None;
    }
    let content = object["message"]["content"].as_str()?;
    let payload = content
        .strip_prefix("<cross-session-message ")
        .and_then(|wrapped| wrapped.split_once('>'))
        .and_then(|(_, body)| body.strip_suffix("</cross-session-message>"))
        .unwrap_or(content)
        .trim_start();
    let (id, body) = payload.strip_prefix("CHECKLIST_REPLY ")?.split_once(':')?;
    if id != message.to_string() {
        return None;
    }
    let body = body.trim();
    (!body.is_empty() && body.len() <= MAX_CONTENT && !body.contains('\0'))
        .then(|| Frame::Reply(body.to_owned()))
}
