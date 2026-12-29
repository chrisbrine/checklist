//! Reads what the shared pages of the Mac app read, as the app asks for it (CL-993).

use crate::net::Http;
use reqwest::StatusCode;
use serde_json::Value;

#[path = "page_names.rs"]
mod page_names;
pub(crate) use page_names::check;

/// Reads every example of this suite and compares its names. An answer without a row proves nothing.
pub(crate) async fn read_examples(suite: &str, http: &Http, owner: &str, project: &str) {
    let examples = page_names::examples(suite, project);
    assert!(!examples.is_empty(), "{suite} has no example");
    for (address, is_text) in examples {
        let request = http
            .native
            .get(format!("{}/v1/owner/web{address}", http.url))
            .bearer_auth(owner);
        let reply = request.send().await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK, "{address}");
        let text = reply.text().await.unwrap();
        assert!(!text.is_empty(), "{address}");
        if !is_text {
            let body: Value = serde_json::from_str(&text).unwrap();
            assert!(has_content(&body["data"]), "{address} is empty: {text}");
            check(&address, &body);
            page_names::kept(suite, &address, project, &body);
        }
    }
}

fn has_content(data: &Value) -> bool {
    let filled = |value: &Value| value.as_array().is_some_and(|rows| !rows.is_empty());
    data["item"].is_object()
        || data["groups"].is_object()
        || filled(&data["rows"])
        || filled(&data["projects"])
        || filled(&data["tickets_page"]["units"])
        || filled(&data["tickets_page"]["tasks"])
}
