//! Shared Unix-socket framing, zeroization, and live-session selection helpers for
//! `checklist integration connect|edit --token-stdin` container-host brokering (`CL-751`).

use checklist_client::commands::{zeroize_bytes, zeroize_string};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
};
use uuid::Uuid;

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_REPLY_BYTES: usize = 256 * 1024;

/// RAII wrapper that zeroizes `params.secret_payload` on every drop path (`a-1`).
pub struct SecretRequestGuard(Option<Value>);

impl SecretRequestGuard {
    fn new(request: Value) -> Self {
        Self(Some(request))
    }

    fn as_value(&self) -> &Value {
        self.0.as_ref().expect("request not yet taken")
    }

    pub fn take(&mut self) -> Value {
        self.0.take().expect("request not yet taken")
    }
}

impl Drop for SecretRequestGuard {
    fn drop(&mut self) {
        if let Some(ref mut req) = self.0 {
            zeroize_request_secret(req);
        }
    }
}

fn zeroize_request_secret(request: &mut Value) {
    if let Some(Value::String(secret)) = request
        .get_mut("params")
        .and_then(|p| p.get_mut("secret_payload"))
    {
        zeroize_string(secret);
    }
}

/// Read one bounded request, parse its id/session selector, and match against `candidates`.
pub fn prepare_guarded_request(
    stream: &mut impl Read,
    candidates: &[(Uuid, String)],
    cwd: Option<&str>,
) -> Result<(SecretRequestGuard, Value, usize), Value> {
    let guard = match read_bounded_request(stream) {
        Ok(req) => SecretRequestGuard::new(req),
        Err((code, msg)) => return Err(error_reply(Value::Null, code, msg)),
    };
    let id = guard.as_value().get("id").cloned().unwrap_or(Value::Null);
    let requested = parse_requested_session(guard.as_value())
        .map_err(|msg| error_reply(id.clone(), "INVALID_INPUT", msg))?;
    let idx = select_session_index(candidates, cwd, requested, &id)?;
    Ok((guard, id, idx))
}

pub fn integration_socket_path(main_socket: &std::path::Path) -> io::Result<std::path::PathBuf> {
    let sibling = main_socket.with_file_name("checklist-host-integration.sock");
    if sibling == main_socket {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket collision",
        ));
    }
    Ok(sibling)
}

fn parse_requested_session(request: &Value) -> Result<Option<Uuid>, &'static str> {
    match request["params"].get("session_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => Uuid::parse_str(raw.trim())
            .map(Some)
            .map_err(|_| "session_id must be a valid UUID"),
        Some(_) => Err("session_id must be a UUID string"),
    }
}

/// Choose the single matching index from `candidates` `(session_id, workspace_path)`.
fn select_session_index(
    candidates: &[(Uuid, String)],
    cwd: Option<&str>,
    requested: Option<Uuid>,
    id: &Value,
) -> Result<usize, Value> {
    let mut indices: Vec<usize> = (0..candidates.len())
        .filter(|&i| requested.is_none_or(|t| candidates[i].0 == t))
        .collect();
    if indices.is_empty() {
        return Err(error_reply(
            id.clone(),
            "NO_ACTIVE_SESSION",
            "No active Checklist conversation session found for this provider. Make a Checklist MCP tool call in this conversation first, or set CHECKLIST_ACCESS_TOKEN.",
        ));
    }
    if indices.len() > 1
        && let Some(cwd) = cwd
    {
        let narrowed: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| path_matches_workspace(cwd, &candidates[i].1))
            .collect();
        if !narrowed.is_empty() {
            indices = narrowed;
        }
    }
    if indices.len() == 1 {
        return Ok(indices[0]);
    }
    let list: Vec<Value> = indices
        .iter()
        .map(|&i| {
            json!({"session_id": candidates[i].0.to_string(), "workspace_path": candidates[i].1})
        })
        .collect();
    Err(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "error": {
                "code": "AMBIGUOUS_SESSION",
                "message": "Multiple live Checklist sessions belong to this provider; pass --session-id <UUID>.",
                "details": {"sessions": list},
            }
        }
    }))
}

fn path_matches_workspace(cwd: &str, workspace: &str) -> bool {
    let ws = workspace.trim_end_matches('/');
    cwd == ws || cwd.starts_with(&format!("{ws}/"))
}

/// Read one bounded JSON-line frame and zeroize both the stack chunk and accumulated buffer.
fn read_bounded_request(stream: &mut impl Read) -> Result<Value, (&'static str, &'static str)> {
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 4096];
    let res = read_line_into(stream, &mut raw, &mut chunk);
    zeroize_bytes(&mut chunk);
    let parsed = res.and_then(|()| {
        serde_json::from_slice::<Value>(&raw).map_err(|_| {
            (
                "INVALID_INPUT",
                "integration stdin request must be valid JSON",
            )
        })
    });
    zeroize_bytes(&mut raw);
    parsed
}

fn read_line_into(
    stream: &mut impl Read,
    raw: &mut Vec<u8>,
    chunk: &mut [u8],
) -> Result<(), (&'static str, &'static str)> {
    loop {
        let n = stream.read(chunk).map_err(|_| {
            (
                "HOST_UNAVAILABLE",
                "failed reading integration stdin request",
            )
        })?;
        if n == 0 {
            return (!raw.is_empty())
                .then_some(())
                .ok_or(("INVALID_INPUT", "empty integration stdin request"));
        }
        if raw.len() + n > MAX_REQUEST_BYTES {
            return Err(("INVALID_INPUT", "integration stdin request exceeds 64 KiB"));
        }
        if let Some(pos) = chunk[..n].iter().position(|&b| b == b'\n') {
            raw.extend_from_slice(&chunk[..pos]);
            return Ok(());
        }
        raw.extend_from_slice(&chunk[..n]);
    }
}

pub fn write_reply(mut stream: &UnixStream, reply: &Value) -> io::Result<()> {
    let mut line = serde_json::to_vec(reply).map_err(io::Error::other)?;
    if line.len() > MAX_REPLY_BYTES {
        return Err(io::Error::other("integration stdin reply exceeds limit"));
    }
    line.push(b'\n');
    stream.write_all(&line)?;
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}

pub fn error_reply(id: Value, code: &str, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "error": {
                "code": code,
                "message": message,
                "details": {},
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_session_index_disambiguates_by_cwd_and_explicit_session_id() {
        let (u1, u2, u3) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let list = [
            (u1, "/workspaces/alpha".to_owned()),
            (u2, "/workspaces/beta".to_owned()),
            (u3, "/workspaces/beta".to_owned()),
        ];
        let id = json!(1);
        assert_eq!(
            select_session_index(&[], None, None, &id).unwrap_err()["result"]["error"]["code"],
            "NO_ACTIVE_SESSION"
        );
        assert_eq!(
            select_session_index(&list[..1], None, None, &id).unwrap(),
            0
        );
        assert_eq!(
            select_session_index(&list[..2], Some("/workspaces/alpha/sub"), None, &id).unwrap(),
            0
        );
        let ambig =
            select_session_index(&list[1..], Some("/workspaces/beta"), None, &id).unwrap_err();
        assert_eq!(ambig["result"]["error"]["code"], "AMBIGUOUS_SESSION");
        assert_eq!(
            ambig["result"]["error"]["details"]["sessions"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            select_session_index(&list[1..], Some("/workspaces/beta"), Some(u3), &id).unwrap(),
            1
        );
        assert_eq!(
            select_session_index(&list[..1], None, Some(Uuid::new_v4()), &id).unwrap_err()["result"]
                ["error"]["code"],
            "NO_ACTIVE_SESSION"
        );
    }

    #[test]
    fn socket_framing_rejects_oversized_and_never_echoes_secret() {
        const SECRET: &str = "gitea_super_secret_token_do_not_log_987654";
        let (mut client, mut host) = UnixStream::pair().unwrap();
        let req = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "checklist/integration_stdin",
            "params": {"action": "connect", "provider_id": "gitea", "secret_payload": SECRET}
        });
        let worker = std::thread::spawn(move || {
            let parsed = read_bounded_request(&mut host).unwrap();
            assert_eq!(parsed["params"]["secret_payload"], SECRET);
            write_reply(
                &host,
                &json!({"jsonrpc": "2.0", "id": parsed["id"], "result": {"command_outcome": "succeeded"}}),
            )
            .unwrap();
        });
        let mut wire = serde_json::to_vec(&req).unwrap();
        wire.push(b'\n');
        client.write_all(&wire).unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        worker.join().unwrap();
        assert!(!reply.contains(SECRET));
        let parsed: Value = serde_json::from_str(reply.trim()).unwrap();
        assert_eq!(parsed["result"]["command_outcome"], "succeeded");

        let oversized = vec![b'a'; MAX_REQUEST_BYTES + 16];
        assert_eq!(
            read_bounded_request(&mut &oversized[..]).unwrap_err().0,
            "INVALID_INPUT"
        );
    }

    #[test]
    fn secret_request_guard_zeroizes_on_early_drop() {
        let mut req = json!({"params": {"secret_payload": "gitea_early_drop_secret_123"}});
        zeroize_request_secret(&mut req);
        assert_eq!(req["params"]["secret_payload"], "");
        let guard = SecretRequestGuard::new(
            json!({"id": 7, "params": {"secret_payload": "gitea_guarded_secret_456"}}),
        );
        assert_eq!(guard.as_value()["id"], 7);
        drop(guard);
    }
}
