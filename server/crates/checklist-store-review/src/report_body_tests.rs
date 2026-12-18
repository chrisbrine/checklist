use super::*;

#[test]
fn report_digest_covers_the_serialized_measures() {
    let body = "Reviewer observation";
    let mut args = json!({"title":"Report","body":body});
    let plain = parse_report(&args).unwrap();
    assert_eq!(plain.bytes.as_ref(), body.as_bytes());
    assert_eq!(plain.digest, Digest::hash(body.as_bytes()));
    args["measures"] =
        json!([{"name":"latency","unit":"ms","limit":12,"before":10,"after":13}]);
    let measured = parse_report(&args).unwrap();
    let bytes = std::str::from_utf8(&measured.bytes).unwrap();
    let (_, json) = bytes.rsplit_once(":\n").unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(json).unwrap(),
        args["measures"]
    );
    assert_eq!(measured.digest, Digest::hash(bytes.as_bytes()));
}

#[test]
fn body_limit_is_64000_bytes_with_a_named_refusal() {
    let measures = json!([{"name":"latency","unit":"ms","limit":12,"before":10,"after":11}]);
    let mut args = json!({"title":"Report","body":"a".repeat(BODY_LIMIT),"measures":measures});
    assert!(parse_report(&args).is_ok());
    args["body"] = json!("a".repeat(BODY_LIMIT + 1));
    let Err(Fault::Rule("INVALID_INPUT", details)) = parse_report(&args) else {
        panic!("a body above the limit must name its field");
    };
    assert_eq!(details["field"], "body");
    args["body"] = json!("é".repeat(BODY_LIMIT / 2 + 1));
    assert!(parse_report(&args).is_err());
}

#[test]
fn invalid_report_measure_names_its_field() {
    let args = json!({"title":"Report","body":"Observation","measures":[
        {"name":"latency","unit":"ms","limit":12,"before":10,"after":false}
    ]});
    let Err(Fault::Rule("INVALID_INPUT", details)) = parse_report(&args) else {
        panic!("expected a structured measure refusal");
    };
    assert_eq!(details["field"], "measures[0].after");
}
