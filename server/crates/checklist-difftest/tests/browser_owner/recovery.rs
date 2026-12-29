use super::*;

#[tokio::test]
async fn receipt_retry_requires_the_original_reader_issuer() {
    let (f, reader, http, _server) = writer_http_fixture().await;
    let browser = Browser(&http, &reader);
    let args = request_args("answer");
    let done = browser.submit(ANSWER, &args).await;
    assert_eq!(done["result"]["state"], "answered");
    assert_eq!(f.count_responses().await, 1);

    assert_fresh_retry(&f, &browser, &args, &done).await;
    assert_eq!(f.count_responses().await, 1);
    let other_reader = reader::enroll_all(&f).await;
    let other_browser = Browser(&http, &other_reader);
    other_browser
        .actions(&BrowserAction::ALL.map(BrowserAction::method))
        .await;
    let before = counts(&f).await;
    refused(
        other_browser.challenge(ANSWER, &args, done["command_id"].as_str()),
        StatusCode::CONFLICT,
        Some("IDEMPOTENCY_CONFLICT"),
    )
    .await;
    assert_eq!(counts(&f).await, before);
    assert_eq!(f.count_responses().await, 1);
}

pub(super) async fn assert_fresh_retry(
    f: &Fixture,
    browser: &Browser<'_>,
    args: &Value,
    done: &Value,
) {
    let before = counts(f).await;
    let retry = body(browser.challenge(ANSWER, args, done["command_id"].as_str())).await;
    let again = body(browser.signed(browser.command_with(ANSWER, args, &retry), &retry)).await;
    assert_eq!(&again, done);
    assert_eq!(counts(f).await, (before.0 + 1, before.1, before.2));
}
