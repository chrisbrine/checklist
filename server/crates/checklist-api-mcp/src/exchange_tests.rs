use super::*;

#[tokio::test]
async fn json_number_rpc_ids_admit_negative_zero_as_integer_zero() {
    type NumberCase<'a> = (String, bool, Option<&'a str>, bool, Option<&'a str>);
    let fixture = include_str!("../../checklist-api-base/tests/fixtures/json-numbers.json");
    let cases: Vec<NumberCase<'_>> = serde_json::from_str(fixture).unwrap();
    let exact = serde_json::from_str::<Value>("1.00").unwrap()
        != serde_json::from_str::<Value>("1.0").unwrap();
    for (token, finite, _, integer_id, _) in cases {
        check_rpc_id(&token, finite, integer_id, exact).await;
    }
}

async fn check_rpc_id(token: &str, finite: bool, integer_id: bool, exact: bool) {
    let input = format!(r#"{{"jsonrpc":"2.0","id":{token},"method":"ping"}}"#);
    let frame = read_mcp_body(Body::from(input), ORDINARY_FRAME_BYTES)
        .await
        .unwrap();
    let parsed = parse_mcp_rpc(&frame);
    assert_eq!(parsed.is_ok(), finite, "{token}");
    let parsed = match parsed {
        Ok(parsed) => parsed,
        Err(McpInputError::InvalidJson) => return,
        Err(McpInputError::TooLarge) => panic!("unexpected size refusal for {token}"),
    };
    let id = parsed.as_ref().and_then(|(rpc, _)| rpc.id.as_ref());
    let integer_id = integer_id && (exact || token != "-0");
    assert_eq!(parsed.is_some() && valid_rpc_id(id), integer_id, "{token}");
    if token == "-0" {
        assert_eq!(id.and_then(Value::as_i64), exact.then_some(0));
    }
}

#[tokio::test]
async fn single_pass_mcp_parse_preserves_strict_errors() {
    for (raw, expected) in [
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{"a":1,"a":2}}"#,
            Err(McpInputError::InvalidJson),
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"ping"}"#,
            Err(McpInputError::InvalidJson),
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","extra":true}"#,
            Ok(false),
        ),
        (r#"{"jsonrpc":"2.0","id":1,"method":"foo{bar"}"#, Ok(true)),
    ] {
        let frame = read_mcp_body(Body::from(raw), ORDINARY_FRAME_BYTES)
            .await
            .unwrap();
        assert_eq!(
            parse_mcp_rpc(&frame).map(|opt| opt.is_some()),
            expected,
            "{raw}"
        );
    }
}
