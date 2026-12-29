//! One read as a browser and as the Mac app asks for it, with its names compared with the app (CL-993).

use crate::{
    fixtures::Fixture,
    net::{Http, body},
    reader::Reader,
};
use reqwest::Method;
use serde_json::Value;

#[path = "page_names.rs"]
mod page_names;
pub(crate) use page_names::{check, examples, kept};

pub(crate) async fn read(http: &Http, reader: &Reader, path: &str) -> Value {
    let reply = body(http.browser_request(&http.gateway, Method::GET, path, reader)).await;
    check(path, &reply);
    reply
}

pub(crate) async fn read_native(http: &Http, f: &Fixture, path: &str) -> Value {
    let request = http.native.get(format!("{}/v1/owner/web{path}", http.url));
    let reply = body(request.bearer_auth(&f.owner.access_token)).await;
    check(path, &reply);
    reply
}
