use super::*;

// An independent ceiling, deliberately not generated from the routing table.
pub(super) const BROWSER_WRITES: [&str; 4] = [
    "human_request_answer",
    "human_request_cancel",
    "human_request_snooze",
    "message_send",
];

pub(super) fn media_methods() -> impl Iterator<Item = &'static str> {
    use checklist_domain::{media_decisions, media_intake};
    use checklist_store_media_authoring as authoring;
    authoring::METHODS
        .iter()
        .map(|m| m.name())
        .chain(media_intake::METHODS.iter().map(|m| m.name()))
        .chain(media_decisions::METHODS.iter().map(|m| m.name()))
}

#[test]
fn browser_write_ceiling_is_independent_of_the_enum_and_router() {
    use checklist_api_identity::browser::owner_route;
    use std::collections::BTreeSet;
    let expected = BROWSER_WRITES.into_iter().collect::<BTreeSet<_>>();
    let listed = BrowserAction::ALL.map(BrowserAction::method);
    assert_eq!(listed.len(), expected.len());
    assert_eq!(BTreeSet::from(listed), expected);
    let permitted = BrowserAction::ALL
        .into_iter()
        .filter(|action| BrowserCapability::allows_write(&BrowserCapability::ALL, *action))
        .map(BrowserAction::method)
        .collect::<BTreeSet<_>>();
    assert_eq!(permitted, expected);
    for method in media_methods().chain(BROWSER_WRITES) {
        let path = format!("/v1/commands/{method}");
        assert_eq!(
            BrowserAction::path(&path).is_some(),
            expected.contains(method)
        );
        assert_eq!(owner_route(&Method::POST, &path), expected.contains(method));
    }
}

pub(super) async fn check_media_ingress(browser: &Browser<'_>) {
    for method in media_methods() {
        let path = format!("/v1/commands/{method}");
        let backend = browser
            .0
            .browser_request(&browser.0.gateway, Method::POST, &path, browser.1);
        refused(backend, StatusCode::FORBIDDEN, None).await;
        // The identity fixture may omit an entire native domain route.
        let public = browser
            .0
            .browser_request(&browser.0.native, Method::POST, &path, browser.1);
        let status = public.send().await.unwrap().status();
        assert!(
            matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{path} {status}"
        );
    }
}
