use super::*;

#[test]
fn http_cursor_page_validator_rotates_without_changing_cursor_binding() {
    let input = Input {
        http_summary: Some(String::new()),
        ..Input::default()
    };
    let mut page = SearchPage {
        scoped: 2,
        matched: 2,
        units: vec![],
        more: true,
        next: Some("next".into()),
        previous: None,
        binding: "scope-query-fence".into(),
        query_key: "scope-query".into(),
        now: 3600,
        pattern: String::new(),
    };
    let original = validator(&input, &page);
    page.now = 7199;
    assert_eq!(validator(&input, &page), original);
    page.now = 7200;
    assert_ne!(validator(&input, &page), original);
    assert_eq!(validator(&Input::default(), &page), page.binding);
    page.more = false;
    page.next = None;
    assert_eq!(validator(&input, &page), page.binding);
}
