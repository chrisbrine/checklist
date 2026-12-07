use super::*;
use axum::{Json, body::Body};

fn render(read: Read<'_>, data: Value, conditional: bool) -> Response {
    let mut request = Request::builder();
    if conditional {
        request = request.header(header::IF_NONE_MATCH, "\"1-tag\"");
    }
    let (parts, _) = request.body(Body::empty()).unwrap().into_parts();
    let view = ResourceView {
        data,
        etag: "unused".into(),
    };
    respond(
        |_, data| Json(data.clone()).into_response(),
        &parts,
        read,
        view,
    )
    .unwrap()
}

#[tokio::test]
async fn ticket_pages_send_private_headers_and_keep_validator_metadata_off_the_wire() {
    for read in [Read::Tickets(None), Read::Tickets(Some("project"))] {
        assert_reusable(read).await;
    }
}

async fn assert_reusable(read: Read<'_>) {
    let first = render(
        read,
        json!({"tasks":[],"_http_ticket_etag":"\"1-tag\""}),
        false,
    );
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()[header::CACHE_CONTROL], "private, no-cache");
    assert_eq!(first.headers()[header::ETAG], "\"1-tag\"");
    let body = axum::body::to_bytes(first.into_body(), 100).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"data":{"tasks":[]}})
    );

    let repeat = render(
        read,
        json!({"tasks":[],"_http_ticket_etag":"\"1-tag\""}),
        true,
    );
    assert_eq!(repeat.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(repeat.headers()[header::CACHE_CONTROL], "private, no-cache");
    assert_eq!(repeat.headers()[header::ETAG], "\"1-tag\"");
    assert!(
        axum::body::to_bytes(repeat.into_body(), 0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn private_forms_and_other_cursor_reads_stay_no_store() {
    for (read, data) in [
        (
            Read::Tickets(None),
            json!({"tickets_page":{"overview_requests":[{"id":"request"}]}}),
        ),
        (
            Read::Attachments("project", "ticket"),
            json!({"attachments":[],"next_cursor":"opaque"}),
        ),
    ] {
        let response = render(read, data, true);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert!(!response.headers().contains_key(header::ETAG));
    }
}
