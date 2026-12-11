use axum::{
    Router,
    extract::Request,
    http::{HeaderMap, StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use checklist_api::base::limits::MAX_REQUEST_TARGET;

pub(in crate::base) fn authority_ingress(router: Router, authority: Authority) -> Router {
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        admit_authority(request, next, authority.clone())
    }))
}

async fn admit_authority(mut request: Request, next: Next, authority: Authority) -> Response {
    if let Err(status) = check_authority(&request, &authority) {
        return status.into_response();
    }
    strip_proxy_headers(request.headers_mut());
    next.run(request).await
}

fn strip_proxy_headers(headers: &mut HeaderMap) {
    headers.remove(header::COOKIE);
    let forged: Vec<_> = headers
        .keys()
        .filter(|name| {
            let name = name.as_str();
            matches!(name, "forwarded" | "x-real-ip")
                || name.starts_with("x-forwarded-")
                || name.starts_with("remote-")
                || name.starts_with("x-authelia-")
        })
        .cloned()
        .collect();
    for name in forged {
        headers.remove(name);
    }
}

fn check_authority(request: &Request, expected: &Authority) -> Result<(), StatusCode> {
    if target_too_long(request) {
        return Err(StatusCode::URI_TOO_LONG);
    }
    if request.uri().authority().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut hosts = request.headers().get_all(header::HOST).iter();
    if !hosts.next().is_some_and(|host| {
        host.as_bytes()
            .eq_ignore_ascii_case(expected.as_str().as_bytes())
    }) || hosts.next().is_some()
    {
        return Err(StatusCode::MISDIRECTED_REQUEST);
    }
    Ok(())
}

pub(super) fn target_too_long(request: &Request) -> bool {
    request
        .uri()
        .path_and_query()
        .is_some_and(|path| path.as_str().len() > MAX_REQUEST_TARGET)
}

#[cfg(test)]
mod cookie_tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn ingress_strips_every_cookie_header() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("authelia_session=fixture"),
        );
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("__Host-checklist-session=fixture"),
        );
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer fixture"),
        );
        strip_proxy_headers(&mut headers);
        assert!(!headers.contains_key(header::COOKIE));
        assert!(headers.contains_key(header::AUTHORIZATION));
    }
}
