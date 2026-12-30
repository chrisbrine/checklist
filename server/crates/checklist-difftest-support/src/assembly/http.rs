use super::operation_wait;
use crate::identity::{Key, native_binding};
use checklist_client::commands;
use checklist_domain::identity::{BrokerBinding, Digest, Envelope};
use checklist_store_identity::Credentials;
use reqwest::{RequestBuilder, Response, StatusCode, Url, header};
use serde_json::Value;
use std::{
    env,
    error::Error,
    fs,
    future::Future,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    pin::Pin,
    process::Child,
    sync::Once,
};
use uuid::Uuid;

pub fn binding(role: &str, conversation: &str, capabilities: &[&str]) -> BrokerBinding {
    let mut binding = native_binding();
    binding.conversation = conversation.into();
    binding.native_installation = format!("3i-{conversation}");
    binding.roles = [role.to_owned()].into();
    binding.capabilities = capabilities.iter().map(|cap| (*cap).into()).collect();
    binding
}

pub(super) struct ServerProcess(pub(super) Child);

impl ServerProcess {
    pub(super) fn stop(&mut self) -> std::io::Result<()> {
        if self.0.try_wait()?.is_none() {
            self.0.kill()?;
            self.0.wait()?;
        }
        Ok(())
    }
}

pub(super) struct EdgeTask(pub(super) tokio::task::JoinHandle<()>);

impl Drop for EdgeTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

pub struct Admission {
    pub id: Uuid,
    pub proof: String,
}

pub fn sign(
    request: RequestBuilder,
    caller: &Credentials,
    envelope: &Envelope,
    key: &Key,
) -> RequestBuilder {
    request
        .header("Checklist-Device-Id", &caller.issuer_id)
        .header("Checklist-Challenge-Id", envelope.challenge_id.to_string())
        .header("Checklist-Signature", key.wire_signature(envelope))
}

pub fn send(request: RequestBuilder) -> Pin<Box<dyn Future<Output = Response> + Send>> {
    Box::pin(async move { transport_result(request.send().await) })
}

fn transport_result<T>(result: Result<T, reqwest::Error>) -> T {
    result.unwrap_or_else(|error| {
        let route = error.url().map_or("/{route}", route_template);
        let io_kind = std::iter::successors(error.source(), |&source| source.source())
            .find_map(|source| source.downcast_ref::<std::io::Error>())
            .map(std::io::Error::kind);
        let (connect, timeout) = (error.is_connect(), error.is_timeout());
        panic!("{route}: disposable 3I transport error (connect={connect}, timeout={timeout}, io={io_kind:?})");
    })
}

fn route_template(url: &Url) -> &'static str {
    let path = url.path();
    if path.starts_with("/v1/operations/") && path.ends_with("/wait") {
        return operation_wait::ROUTE;
    }
    "/{route}"
}

pub fn json_response(
    request: RequestBuilder,
    status: StatusCode,
) -> Pin<Box<dyn Future<Output = (header::HeaderMap, Value)> + Send>> {
    Box::pin(async move { response_json(send(request).await, status).await })
}

pub async fn response_json(reply: Response, status: StatusCode) -> (header::HeaderMap, Value) {
    let actual = reply.status();
    let path = route_template(reply.url());
    let headers = reply.headers().clone();
    let bytes = response_bytes(reply).await;
    let value: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("{path} returned non-JSON HTTP {actual}"));
    assert_eq!(
        actual,
        status,
        "{path}: {}",
        value["error"]["code"].as_str().unwrap_or("no-code")
    );
    (headers, value)
}

pub async fn response_bytes(mut reply: Response) -> Vec<u8> {
    let path = route_template(reply.url());
    let limit = commands::FRAME_BYTES;
    let too_large = || {
        if path == operation_wait::ROUTE {
            operation_wait::no_error_code();
        }
        panic!("{path}: response exceeds {limit} bytes");
    };
    if reply.content_length().is_some_and(|n| n > limit as u64) {
        too_large();
    }
    let mut bytes = Vec::new();
    loop {
        let read = reply.chunk().await;
        if path == operation_wait::ROUTE && read.is_err() {
            operation_wait::no_error_code();
        }
        let Some(chunk) = transport_result(read) else {
            return bytes;
        };
        if chunk.len() > limit - bytes.len() {
            too_large();
        }
        bytes.extend_from_slice(&chunk);
    }
}

pub(super) fn required_path(variable: &str) -> PathBuf {
    env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("{variable} is required for the assembled 3I gate"))
}

pub(super) fn report_binary(binary: &Path) {
    static PRINT: Once = Once::new();
    PRINT.call_once(|| print_binary_digest(binary));
}

fn print_binary_digest(binary: &Path) {
    let mut file = fs::File::open(binary).expect("open assembled executable for evidence");
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).expect("hash assembled executable");
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    let digest = Digest::from_slice(digest.finish().as_ref()).unwrap();
    println!("3I assembled executable SHA-256 {digest}");
}

pub(super) fn put(directory: &Path, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
    let path = directory.join(name);
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .expect("open disposable fixture file")
        .write_all(content.as_ref())
        .expect("write disposable fixture file");
    path
}
