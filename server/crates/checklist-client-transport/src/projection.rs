use crate::{
    Error, REQUEST_TIME,
    http::{read_json, send},
};
use reqwest::{
    RequestBuilder, Response, StatusCode,
    header::{self, HeaderValue},
};
use serde_json::Value;

#[derive(Default)]
pub struct ProjectionCache {
    snapshot: Option<(HeaderValue, Value)>,
}

impl ProjectionCache {
    pub fn invalidate(&mut self) {
        self.snapshot = None;
    }

    /// Keep only private revalidatable responses with a strong opaque ETag.
    pub async fn refresh(&mut self, request: RequestBuilder) -> Result<Value, Error> {
        let response = send(self.conditional(request)).await?;
        self.update(response).await
    }

    fn conditional(&self, request: RequestBuilder) -> RequestBuilder {
        let request = request.timeout(REQUEST_TIME);
        match &self.snapshot {
            Some((tag, _)) => request.header(header::IF_NONE_MATCH, tag),
            None => request,
        }
    }

    async fn update(&mut self, response: Response) -> Result<Value, Error> {
        let status = response.status();
        if status == StatusCode::NOT_MODIFIED {
            return self.revalidated(&response);
        }
        if !status.is_server_error() {
            self.invalidate();
        }
        if !status.is_success() {
            return Err(Error::Http(status));
        }
        let tag = response
            .headers()
            .get(header::ETAG)
            .filter(|tag| strong_tag(tag) && cacheable(&response))
            .cloned();
        let value = read_json(response).await?;
        if let Some(tag) = tag {
            self.snapshot = Some((tag, value.clone()));
        }
        Ok(value)
    }

    fn revalidated(&mut self, response: &Response) -> Result<Value, Error> {
        let (tag, value) = self
            .snapshot
            .take()
            .ok_or(Error::Protocol("304 without an authorized snapshot"))?;
        if !cacheable(response) || response.headers().get(header::ETAG) != Some(&tag) {
            return Err(Error::Protocol("304 validator or cache policy changed"));
        }
        self.snapshot = Some((tag, value.clone()));
        Ok(value)
    }
}

fn strong_tag(tag: &HeaderValue) -> bool {
    let bytes = tag.as_bytes();
    bytes.len() > 2
        && bytes.len() <= 1024
        && bytes[0] == b'"'
        && bytes[bytes.len() - 1] == b'"'
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|&b| b.is_ascii_graphic() && b != b'"')
        && bytes[1..bytes.len() - 1]
            .iter()
            .any(|b| !b.is_ascii_digit())
}

fn cacheable(response: &Response) -> bool {
    let headers = response.headers().get_all(header::CACHE_CONTROL);
    let values = headers.iter().map(HeaderValue::to_str);
    let mut directives = Vec::new();
    for value in values {
        let Ok(value) = value else { return false };
        directives.extend(value.split(',').map(str::trim));
    }
    has_cache_policy(directives)
}

fn has_cache_policy(directives: Vec<&str>) -> bool {
    let mut private = false;
    let mut revalidate = false;
    for directive in directives {
        if directive.eq_ignore_ascii_case("no-store") {
            return false;
        }
        private |= directive.eq_ignore_ascii_case("private");
        revalidate |= directive.eq_ignore_ascii_case("no-cache");
    }
    private && revalidate
}
