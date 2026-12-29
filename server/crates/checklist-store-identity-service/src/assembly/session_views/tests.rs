use super::*;

fn parse(args: Value) -> Result<SessionPage<'static>, ReadError> {
    static KEY: std::sync::LazyLock<CursorKey> =
        std::sync::LazyLock::new(|| CursorKey::new(1, [7; 32]));
    SessionPage::parse(&args, &KEY, "caller")
}

fn field(result: Result<SessionPage<'static>, ReadError>) -> Value {
    match result.err() {
        Some(ReadError::Rule("INVALID_INPUT", details)) => details["field"].clone(),
        _ => Value::Null,
    }
}

#[test]
fn session_page_defaults_to_open_sessions_and_fifty_rows() {
    let page = parse(json!({"project_id":"p"})).expect("default page");
    assert!(!page.include_ended);
    assert!(page.after_id.is_none());
    assert_eq!(page.limit, 50);
    let page = parse(json!({"project_id":"p","include_ended":true,"limit":200})).expect("max page");
    assert!(page.include_ended);
    assert_eq!(page.limit, 200);
}

#[test]
fn session_page_refusals_name_the_field() {
    assert_eq!(
        field(parse(json!({"include_ended":"yes"}))),
        "include_ended"
    );
    for limit in [json!(0), json!(201), json!(-1), json!(2.5), json!("50")] {
        assert_eq!(field(parse(json!({"limit":limit}))), "limit");
    }
    assert_eq!(field(parse(json!({"cursor":7}))), "cursor");
}

#[test]
fn session_page_cursor_is_sealed_to_its_scope_and_size() {
    let first = parse(json!({"project_id":"p","limit":2})).expect("first page");
    let rows = vec![json!({"id":"a"}), json!({"id":"b"}), json!({"id":"c"})];
    let data = session_projection(rows, &first).expect("projection");
    assert_eq!(data["sessions"].as_array().map(Vec::len), Some(2));
    let token = data["next_cursor"].clone();
    let second = parse(json!({"project_id":"p","limit":2,"cursor":token})).expect("second page");
    assert_eq!(second.after_id.as_deref(), Some("b"));
    let last = session_projection(vec![json!({"id":"c"})], &second).expect("last page");
    assert!(last.get("next_cursor").is_none());
    for other in [
        json!({"project_id":"q","limit":2,"cursor":token}),
        json!({"project_id":"p","limit":3,"cursor":token}),
        json!({"project_id":"p","limit":2,"include_ended":true,"cursor":token}),
        json!({"project_id":"p","limit":2,"cursor":"forged"}),
    ] {
        assert!(parse(other.clone()).is_err(), "{other}");
    }
}
