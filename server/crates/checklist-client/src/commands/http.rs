use super::{Error, FRAME_BYTES, REQUEST_TIME};
use reqwest::{RequestBuilder, Response, StatusCode, header};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub(crate) fn with_json(request: RequestBuilder, value: &Value) -> Result<RequestBuilder, Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::Invalid("invalid JSON request"))?;
    if bytes.len() > FRAME_BYTES {
        return Err(Error::Invalid("JSON request exceeds the frame limit"));
    }
    Ok(request
        .header(header::CONTENT_TYPE, "application/json")
        .body(bytes))
}

pub(crate) async fn send(request: RequestBuilder) -> Result<Response, Error> {
    let (client, request) = request.build_split();
    let request = request.map_err(|_| Error::Invalid("invalid HTTPS request"))?;
    if request.url().as_str().len() > 16 * 1024 {
        return Err(Error::Invalid("request URL exceeds the limit"));
    }
    client.execute(request).await.map_err(|_| Error::Network)
}

pub(crate) fn media_type(response: &Response, expected: &str) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

pub(crate) fn check_encoding(response: &Response) -> Result<(), Error> {
    if response
        .headers()
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|value| value != "identity")
    {
        return Err(Error::Protocol("compressed Checklist response refused"));
    }
    Ok(())
}

pub(crate) async fn read_json(mut response: Response) -> Result<Value, Error> {
    check_encoding(&response)?;
    if !media_type(&response, "application/json") {
        return Err(Error::Protocol("expected a JSON response"));
    }
    if response
        .content_length()
        .is_some_and(|len| len > FRAME_BYTES as u64)
    {
        return Err(Error::Protocol("response exceeds the frame limit"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Network)? {
        if chunk.len() > FRAME_BYTES - bytes.len() {
            return Err(Error::Protocol("response exceeds the frame limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Protocol("invalid JSON response"))
}

pub(super) async fn read_command_reply(request: RequestBuilder) -> Result<Value, Error> {
    let response = send(request.timeout(REQUEST_TIME)).await?;
    let status = response.status();
    if status.is_server_error()
        || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
    {
        return Err(Error::Http(status));
    }
    reply_value(response).await
}

pub(crate) async fn read_reply(request: RequestBuilder) -> Result<Value, Error> {
    reply_value(send(request.timeout(REQUEST_TIME)).await?).await
}

pub(crate) async fn read_issuer_reply(request: RequestBuilder) -> Result<Value, Error> {
    let response = send(request.timeout(REQUEST_TIME)).await?;
    if response.status() == StatusCode::UNAUTHORIZED {
        return Err(Error::Http(StatusCode::UNAUTHORIZED));
    }
    reply_value(response).await
}

async fn reply_value(response: Response) -> Result<Value, Error> {
    let status = response.status();
    if status.is_success() {
        return read_json(response).await;
    }
    if status.is_redirection() || !media_type(&response, "application/json") {
        return Err(Error::Http(status));
    }
    // Preserve typed outcomes for callers, including refusal receipts.
    let value = read_json(response).await?;
    if value.get("error").is_none() {
        return Err(Error::Http(status));
    }
    Ok(value)
}

pub(crate) async fn read_success<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, Error> {
    let response = send(request.timeout(REQUEST_TIME)).await?;
    if !response.status().is_success() {
        return Err(Error::Http(response.status()));
    }
    let mut value = read_json(response).await?;
    let data = value.get_mut("data").map(Value::take).unwrap_or(value);
    serde_json::from_value(data).map_err(|_| Error::Protocol("invalid Checklist success envelope"))
}
