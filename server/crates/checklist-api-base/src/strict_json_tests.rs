use super::StrictJson;
use checklist_domain::identity::Digest;
use serde_json::{Value, json};

#[test]
fn all_json_container_classes_obey_the_depth_boundary() {
    for mode in 0..3 {
        assert_depth_boundary(mode);
    }
}

fn assert_depth_boundary(mode: usize) {
    for depth in [64, 65] {
        let input = nested_json(mode, depth);
        assert_eq!(
            serde_json::from_str::<StrictJson>(&input).is_ok(),
            depth == 64
        );
    }
}

fn nested_json(mode: usize, depth: usize) -> String {
    (0..depth).fold("0".to_owned(), |value, index| {
        if mode == 0 || (mode == 2 && index % 2 == 0) {
            format!("[{value}]")
        } else {
            format!("{{\"value\":{value}}}")
        }
    })
}

#[test]
fn depth_check_preserves_unique_keys_and_string_escaping() {
    assert!(serde_json::from_str::<StrictJson>(r#"{"a":1,"\u0061":2}"#).is_err());
    let input = serde_json::to_string(&"[{\\\"".repeat(100)).expect("string fixture");
    assert!(serde_json::from_str::<StrictJson>(&input).is_ok());
}

#[test]
fn wire_numbers_keep_the_signed_logical_digest() {
    let args = json!({"metadata":{"rate":0.1},"values":[-0.25,1e-7,-0.0,256]});
    let wire = serde_json::to_vec(&args).unwrap();
    let StrictJson(mut parsed) = serde_json::from_slice(&wire).unwrap();
    assert!(parsed["metadata"]["rate"].is_number());
    assert_eq!(parsed, args);
    let signed = Digest::canonical(&args).unwrap();
    assert_eq!(Digest::canonical(&parsed).unwrap(), signed);
    parsed["metadata"]["rate"] = json!(0.2);
    assert_ne!(Digest::canonical(&parsed).unwrap(), signed);
    assert!(serde_json::from_str::<StrictJson>("1e308").is_ok());
    assert!(serde_json::from_str::<StrictJson>("1e309").is_err());
}

#[test]
fn json_number_signed_digest_matches_plain_cli_decode() {
    type NumberCase<'a> = (String, bool, Option<&'a str>, bool, Option<&'a str>);
    let fixture = include_str!("../tests/fixtures/json-numbers.json");
    let cases: Vec<NumberCase<'_>> = serde_json::from_str(fixture).unwrap();
    for (token, finite, canonical, _, spelling) in cases {
        assert_digest(&token, finite, canonical, spelling.unwrap_or(&token));
    }
}

fn assert_digest(token: &str, finite: bool, canonical: Option<&str>, retained: &str) {
    let input = format!(r#"{{"values":[{token}]}}"#);
    let parsed = serde_json::from_str::<StrictJson>(&input);
    assert_eq!(parsed.is_ok(), finite, "{token}");
    let Ok(StrictJson(server)) = parsed else {
        return;
    };
    let cli: Value = serde_json::from_str(&input).unwrap();
    assert_eq!(server, cli, "{token}");
    assert_eq!(
        server.to_string(),
        format!(r#"{{"values":[{retained}]}}"#),
        "{token}"
    );
    let expected =
        canonical.map(|text| Digest::hash(format!(r#"{{"values":[{text}]}}"#).as_bytes()));
    assert_eq!(Digest::canonical(&server).ok(), expected, "{token}");
    assert_eq!(Digest::canonical(&cli).ok(), expected, "{token}");
}

#[test]
fn quoted_reserved_names_remain_strings() {
    let input = r#"{"metadata":"$serde_json::private::Number"}"#;
    let StrictJson(parsed) = serde_json::from_str(input).unwrap();
    assert_eq!(parsed["metadata"], "$serde_json::private::Number");
}
