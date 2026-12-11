use crate::identity::StrictJson;
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Uri},
};
use checklist_domain::browser_media::{RELEASE_SECRET, Selector};
use checklist_store_core::Error;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Icon {
    pub object_id: String,
    pub object_version: i64,
    pub sha256: String,
}

pub(super) async fn json<T: DeserializeOwned>(uri: &Uri, body: Body) -> Result<T, Error> {
    let value = value(uri, body).await?;
    serde_json::from_value(value).map_err(|_| Error::InvalidInput)
}

async fn value(uri: &Uri, body: Body) -> Result<Value, Error> {
    if uri.query().is_some() {
        return Err(Error::InvalidInput);
    }
    let bytes = to_bytes(body, 16 * 1024)
        .await
        .map_err(|_| Error::InvalidInput)?;
    let StrictJson(value) = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    Ok(value)
}

pub(super) async fn lease(
    uri: &Uri,
    body: Body,
    kind: &str,
) -> Result<(Selector, Option<(u64, u64)>), Error> {
    let mut value = value(uri, body).await?;
    let fields = value.as_object_mut().ok_or(Error::InvalidInput)?;
    if fields.insert("kind".to_owned(), json!(kind)).is_some() {
        return Err(Error::InvalidInput);
    }
    if kind == "media_original"
        && fields
            .remove("representation")
            .as_ref()
            .and_then(Value::as_str)
            != Some("lease")
    {
        return Err(Error::InvalidInput);
    }
    let range = match (fields.remove("offset"), fields.remove("length")) {
        (Some(start), Some(length)) => Some(
            start
                .as_u64()
                .zip(length.as_u64())
                .ok_or(Error::InvalidInput)?,
        ),
        (None, None) => None,
        _ => return Err(Error::InvalidInput),
    };
    let selector = serde_json::from_value(value).map_err(|_| Error::InvalidInput)?;
    Ok((selector, range))
}

pub(super) fn secret(headers: &HeaderMap) -> Result<Option<&str>, Error> {
    let mut values = headers.get_all(RELEASE_SECRET).iter();
    let value = values
        .next()
        .map(|value| value.to_str().map_err(|_| Error::InvalidInput))
        .transpose()?;
    if values.next().is_some() {
        return Err(Error::InvalidInput);
    }
    Ok(value)
}
