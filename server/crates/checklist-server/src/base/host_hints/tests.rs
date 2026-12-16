use super::*;
use axum::http::HeaderValue;

#[test]
fn wake_context_header_is_optional_single_and_strict() {
    let mut headers = HeaderMap::new();
    assert_eq!(wake_context_requested(&headers), Ok(false));
    headers.insert(
        WAKE_CONTEXT_HEADER,
        HeaderValue::from_static(WAKE_CONTEXT_VERSION),
    );
    assert_eq!(wake_context_requested(&headers), Ok(true));
    headers.append(
        WAKE_CONTEXT_HEADER,
        HeaderValue::from_static(WAKE_CONTEXT_VERSION),
    );
    assert_eq!(
        wake_context_requested(&headers),
        Err(StatusCode::BAD_REQUEST)
    );
    for bad in ["", "0", "2", "true", " 1 "] {
        headers.insert(WAKE_CONTEXT_HEADER, HeaderValue::from_static(bad));
        assert_eq!(
            wake_context_requested(&headers),
            Err(StatusCode::BAD_REQUEST),
            "{bad:?}"
        );
    }
}
