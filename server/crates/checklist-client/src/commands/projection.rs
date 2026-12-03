use super::{Error, REQUEST_TIME, Session, read_json, send, validate_name};
use reqwest::{
    Method, Response, StatusCode,
    header::{self, HeaderValue},
};
use serde_json::Value;

impl Session {
    /// Keep one representation and its validator within the original session and query.
    pub fn projection<'a>(
        &'a self,
        name: &'a str,
        query: &'a [(String, String)],
    ) -> Result<Projection<'a>, Error> {
        validate_name(name)?;
        Ok(Projection {
            session: self,
            name,
            query,
            snapshot: None,
        })
    }
}

pub struct Projection<'a> {
    session: &'a Session,
    name: &'a str,
    query: &'a [(String, String)],
    snapshot: Option<(HeaderValue, Value)>,
}

impl Projection<'_> {
    pub fn invalidate(&mut self) {
        self.snapshot = None;
    }

    /// Returns the current representation. Only a private revalidatable response
    /// with a strong opaque ETag can be saved for the next conditional request.
    pub async fn refresh(&mut self) -> Result<Value, Error> {
        let mut request = self
            .session
            .request_with_query(Method::GET, &["v1", "queries", self.name], self.query)
            .timeout(REQUEST_TIME);
        if let Some((tag, _)) = &self.snapshot {
            request = request.header(header::IF_NONE_MATCH, tag);
        }
        let response = send(request).await?;
        if response.status() == StatusCode::NOT_MODIFIED {
            let (tag, value) = self
                .snapshot
                .take()
                .ok_or(Error::Protocol("304 without an authorized snapshot"))?;
            if !cacheable(&response) || response.headers().get(header::ETAG) != Some(&tag) {
                return Err(Error::Protocol("304 validator or cache policy changed"));
            }
            self.snapshot = Some((tag, value.clone()));
            return Ok(value);
        }
        if !response.status().is_success() {
            if !response.status().is_server_error() {
                self.invalidate();
            }
            return Err(Error::Http(response.status()));
        }
        self.invalidate();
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
    let mut private = false;
    let mut revalidate = false;
    for header in response.headers().get_all(header::CACHE_CONTROL) {
        let Ok(directives) = header.to_str() else {
            return false;
        };
        for directive in directives.split(',').map(str::trim) {
            if directive.eq_ignore_ascii_case("no-store") {
                return false;
            }
            private |= directive.eq_ignore_ascii_case("private");
            revalidate |= directive.eq_ignore_ascii_case("no-cache");
        }
    }
    private && revalidate
}
