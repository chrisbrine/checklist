use super::{COMMAND_ADMISSION, COMMAND_ID, http::request_body};
use crate::commands::{Error as ClientError, MAX_COMMAND_ADMISSION_BYTES};
use serde_json::{Value, json};
use uuid::Uuid;

pub use checklist_domain::json_input::mcp::{MAX_MCP_REQUEST_BYTES, decode_mcp_request};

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
