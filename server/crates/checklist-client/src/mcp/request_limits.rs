use super::{COMMAND_ADMISSION, COMMAND_ID, http::request_body};
use crate::commands::{Error as ClientError, MAX_COMMAND_ADMISSION_BYTES};
use serde::de::Error;
use serde_json::{Value, json};
use uuid::Uuid;

const KIB: usize = 1024;
pub const MAX_MCP_REQUEST_BYTES: usize = 1024 * KIB;
const ORDINARY_DECODE_BYTES: usize = 2 * MAX_MCP_REQUEST_BYTES;
const MAX_DECODE_BYTES: usize = 8 * MAX_MCP_REQUEST_BYTES;
const MAX_DEPTH: usize = 64;
const NODE_BYTES: usize = 256;

// Match the /mcp request limits before the broker can resolve local paths.
pub fn decode_mcp_request(frame: &[u8]) -> Result<Value, serde_json::Error> {
    if frame.len() > MAX_MCP_REQUEST_BYTES {
        return Err(limit_error());
    }
    let frame = std::str::from_utf8(frame).map_err(serde_json::Error::custom)?;
    let charge = decoded_charge(frame)?;
    let request: Value = checklist_domain::json_input::decode(frame.as_bytes())?;
    let tool = request["params"]["name"]
        .as_str()
        .filter(|_| request["method"] == "tools/call");
    let (limit, budget) = match tool {
        Some("message_send") => (516 * KIB, ORDINARY_DECODE_BYTES),
        Some("review_record" | "review_draft_save" | "batch_review_record") => {
            (MAX_MCP_REQUEST_BYTES, MAX_DECODE_BYTES)
        }
        _ => (256 * KIB, ORDINARY_DECODE_BYTES),
    };
    if frame.len() > limit || charge > budget {
        return Err(limit_error());
    }
    Ok(request)
}

pub(super) fn check_asset_forward_size(
    request: &Value,
    arguments: Value,
) -> Result<(), ClientError> {
    let mut params = request["params"].clone();
    let uuid = Uuid::nil().to_string();
    params["arguments"] = arguments;
    // The server can place the ID in the arguments or in metadata. Backslashes
    // give the largest JSON encoding of the permitted admission proof bytes.
    params["arguments"]["command_id"] = json!(uuid);
    params["_meta"][COMMAND_ID] = json!(uuid);
    params["_meta"][COMMAND_ADMISSION] = json!("\\".repeat(MAX_COMMAND_ADMISSION_BYTES));
    let body = request_body(&request["id"], "tools/call", &params)?;
    let invalid = |_| ClientError::Invalid("Checklist JSON request exceeds the limit");
    let bytes = serde_json::to_vec(&body).map_err(invalid)?;
    decode_mcp_request(&bytes).map(drop).map_err(invalid)
}

fn decoded_charge(frame: &str) -> Result<usize, serde_json::Error> {
    let mut charge = frame.len() * 4;
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut atom = false;
    for byte in frame.bytes() {
        if quoted {
            quoted = escaped || byte != b'"';
            escaped = !escaped && byte == b'\\';
            continue;
        }
        let (start, boundary) = match byte {
            b'{' | b'[' => {
                depth += 1;
                (true, true)
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                (false, true)
            }
            b'"' => {
                quoted = true;
                (true, true)
            }
            b' ' | b'\n' | b'\t' | b'\r' | b':' | b',' => (false, true),
            _ => (!atom, false),
        };
        atom = !boundary;
        charge += usize::from(start) * NODE_BYTES;
        if depth > MAX_DEPTH || charge > MAX_DECODE_BYTES {
            return Err(limit_error());
        }
    }
    Ok(charge)
}

fn limit_error() -> serde_json::Error {
    serde_json::Error::custom("Checklist JSON request exceeds the limit")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        Digest, Server, Session, Trust,
        mcp::{Mcp, intent_digest},
    };

    type NumberCase = (
        String,
        bool,
        Option<&'static str>,
        bool,
        Option<&'static str>,
    );

    fn cases() -> Vec<NumberCase> {
        let fixture = include_str!("../../../checklist-api-base/tests/fixtures/json-numbers.json");
        serde_json::from_str(fixture).unwrap()
    }

    // The assembled CLI enables arbitrary_precision through its move crate.
    fn exact_numbers_enabled() -> bool {
        let original = serde_json::from_str::<Value>("1.00").unwrap();
        let shorter = serde_json::from_str::<Value>("1.0").unwrap();
        original != shorter
    }

    #[test]
    fn json_number_requests_and_intent_digests() {
        let exact = exact_numbers_enabled();
        for case in cases() {
            assert_request(case, exact);
        }
        assert!(decode_mcp_request(br#"{"same":1e400,"same":0}"#).is_err());
        assert!(decode_mcp_request(br#"{"1e400":"\"-1e400"}"#).is_ok());
        assert!(decode_mcp_request(b"1e400").is_err());
    }

    fn assert_request((token, finite, canonical, _, spelling): NumberCase, exact: bool) {
        let args = format!(r#"{{"value":[{token}]}}"#);
        let input = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"example","arguments":{args}}}}}"#
        );
        let result = decode_mcp_request(input.as_bytes());
        assert_eq!(result.is_ok(), finite, "{token}");
        let Ok(request) = result else { return };
        if !exact {
            return;
        }
        let arguments = &request["params"]["arguments"];
        let retained = spelling.unwrap_or(&token);
        assert_eq!(
            arguments.to_string(),
            format!(r#"{{"value":[{retained}]}}"#),
            "{token}"
        );
        let expected = canonical
            .map(|text| Digest::hash(format!(r#"["example",{{"value":[{text}]}}]"#).as_bytes()));
        assert_eq!(
            intent_digest("example", arguments.as_object().unwrap()).ok(),
            expected
        );
    }

    #[tokio::test]
    async fn json_number_cli_ids_admit_negative_zero_as_integer_zero() {
        check_cli_ids().await;
    }

    async fn check_cli_ids() {
        let session = Session {
            server: Server::new("https://example.invalid", Trust::Platform).unwrap(),
            access: reqwest::header::HeaderValue::from_static("unused"),
        };
        let mut mcp = Mcp::new(session);
        let exact = exact_numbers_enabled();
        for case in cases() {
            assert_id(&mut mcp, case, exact).await;
        }
    }

    async fn assert_id(mcp: &mut Mcp, (token, finite, _, integer_id, _): NumberCase, exact: bool) {
        let input = format!(r#"{{"jsonrpc":"2.0","id":{token},"method":"missing"}}"#);
        let result = decode_mcp_request(input.as_bytes());
        assert_eq!(result.is_ok(), finite, "{token}");
        let Ok(request) = result else { return };
        let reply = mcp.exchange(request).await;
        let integer_id = integer_id && (exact || token != "-0");
        let code = if integer_id { -32601 } else { -32600 };
        assert_eq!(reply["error"]["code"], code, "{token}");
        if token == "-0" {
            assert_eq!(reply["id"].as_i64(), exact.then_some(0));
        }
    }
}
