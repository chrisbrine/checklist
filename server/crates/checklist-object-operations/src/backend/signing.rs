use super::{BucketNames, Error, Locator, Transfer, client, origin};
use aws_sdk_s3::{
    Client,
    presigning::{PresignedRequest, PresigningConfig},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Url, header::HeaderMap};
use ring::digest;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;

pub const GRANT_HEADER: &str = "x-checklist-grant";
pub const CHECKSUM_HEADER: &str = "x-amz-checksum-sha256";

pub fn checksum(bytes: &[u8; 32]) -> String {
    STANDARD.encode(bytes)
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentScope {
    pub role: String,
    pub capability: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserScope {
    pub issuer_id: String,
    pub family_id: Uuid,
    pub project_id: String,
    pub grant_generation: i64,
    pub object_id: Uuid,
    pub object_version: i64,
    pub object_sha256: String,
    pub hold_id: String,
    pub parent_capability: BrowserParent,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserParent {
    #[serde(rename = "projects_read")]
    Projects,
    #[serde(rename = "ticket_detail_read")]
    Ticket,
    #[serde(rename = "needs_you_read")]
    NeedsYou,
    #[serde(rename = "media_read")]
    Media,
}

impl BrowserParent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Projects => "projects_read",
            Self::Ticket => "ticket_detail_read",
            Self::NeedsYou => "needs_you_read",
            Self::Media => "media_read",
        }
    }
}

#[derive(Clone)]
pub struct Signer {
    client: Client,
    origin: Url,
    buckets: BucketNames,
}

/// Persist as the transfer grant's locator JSON. The URL and signature stay out of storage.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantBinding {
    pub locator: Locator,
    target_sha256: [u8; 32],
    pub authority_epoch: i64,
    /// Set by the API after checking the role and capability for an agent mint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_scope: Option<AgentScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_scope: Option<BrowserScope>,
}

impl GrantBinding {
    pub fn matches_target(&self, target: &str) -> bool {
        digest::digest(&digest::SHA256, target.as_bytes()).as_ref() == self.target_sha256
    }
}

/// This value carries a bearer capability. It intentionally has no Debug implementation.
pub struct SignedTransfer {
    pub url: Url,
    pub headers: HeaderMap,
    pub binding: GrantBinding,
}

impl Signer {
    /// Construct a signing primitive for a qualification fixture or an already
    /// qualified deployment. This validates URL shape only; it supplies no proof
    /// that an edge/backend profile passed deployment transfer qualification.
    pub fn new(
        advertised_origin: &str,
        region: &str,
        key: &str,
        secret: &str,
        buckets: BucketNames,
    ) -> Result<Self, Error> {
        let origin = origin(advertised_origin)?;
        if origin.scheme() != "https" {
            return Err(Error::InvalidConfiguration);
        }
        let client = client(&origin, region, key, secret, None)?;
        Ok(Self {
            client,
            origin,
            buckets,
        })
    }

    pub fn advertised_origin(&self) -> &str {
        self.origin.as_str().trim_end_matches('/')
    }

    /// Called after the API has checked the deployment profile, authorization and hold/reservation.
    /// Send the result only after the corresponding binding has committed on the primary.
    pub async fn sign(
        &self,
        id: Uuid,
        authority_epoch: i64,
        locator: Locator,
        transfer: Transfer,
        expiry: Duration,
    ) -> Result<SignedTransfer, Error> {
        if !self.buckets.allows(&locator, transfer)
            || !(1..=300).contains(&expiry.as_secs())
            || expiry.subsec_nanos() != 0
            || authority_epoch < 1
        {
            return Err(Error::InvalidTransfer);
        }
        let config = PresigningConfig::expires_in(expiry).map_err(|_| Error::Signing)?;
        let id = id.to_string();
        let presigned = match transfer {
            Transfer::Get { range } => {
                presign_get(&self.client, &locator, range, id, config).await?
            }
            Transfer::Put { bytes, sha256 } => {
                presign_put(&self.client, &locator, (bytes, sha256), id, config).await?
            }
        };
        self.signed_transfer(locator, transfer, authority_epoch, &presigned)
    }

    fn signed_transfer(
        &self,
        locator: Locator,
        transfer: Transfer,
        authority_epoch: i64,
        presigned: &PresignedRequest,
    ) -> Result<SignedTransfer, Error> {
        let uri = presigned.uri();
        let url = Url::parse(uri).map_err(|_| Error::Signing)?;
        if url.origin() != self.origin.origin() || !locator.route_matches(url.path()) {
            return Err(Error::Signing);
        }
        let query = url.query().ok_or(Error::Signing)?;
        let mut pairs = url.query_pairs();
        let (_, signed) = pairs
            .find(|(key, _)| key == "X-Amz-SignedHeaders")
            .ok_or(Error::Signing)?;
        let required = match transfer {
            Transfer::Get { range: Some(_) } => "host;range;x-checklist-grant",
            Transfer::Get { range: None } => "host;x-checklist-grant",
            Transfer::Put { .. } => "content-length;host;x-amz-checksum-sha256;x-checklist-grant",
        };
        if signed != required {
            return Err(Error::Signing);
        }
        let target = format!("{}?{query}", url.path());
        let headers = copy_non_host_headers(presigned)?;
        Ok(SignedTransfer {
            url,
            headers,
            binding: GrantBinding {
                locator,
                target_sha256: digest::digest(&digest::SHA256, target.as_bytes())
                    .as_ref()
                    .try_into()
                    .expect("SHA-256"),
                authority_epoch,
                agent_scope: None,
                browser_scope: None,
            },
        })
    }
}

async fn presign_get(
    client: &Client,
    locator: &Locator,
    range: Option<super::ReadRange>,
    id: String,
    config: PresigningConfig,
) -> Result<PresignedRequest, Error> {
    let mut op = client
        .get_object()
        .bucket(locator.bucket())
        .key(locator.key());
    if let Some(range) = range {
        op = op.range(range.header());
    }
    op.customize()
        .mutate_request(move |req| {
            req.headers_mut().insert(GRANT_HEADER, id.clone());
        })
        .presigned(config)
        .await
        .map_err(|_| Error::Signing)
}

async fn presign_put(
    client: &Client,
    locator: &Locator,
    (bytes, sha256): (u64, [u8; 32]),
    id: String,
    config: PresigningConfig,
) -> Result<PresignedRequest, Error> {
    let bytes = i64::try_from(bytes).map_err(|_| Error::InvalidTransfer)?;
    client
        .put_object()
        .bucket(locator.bucket())
        .key(locator.key())
        .content_length(bytes)
        .checksum_sha256(checksum(&sha256))
        .customize()
        .mutate_request(move |req| {
            req.headers_mut().insert(GRANT_HEADER, id.clone());
        })
        .presigned(config)
        .await
        .map_err(|_| Error::Signing)
}

fn copy_non_host_headers(presigned: &PresignedRequest) -> Result<HeaderMap, Error> {
    let mut headers = HeaderMap::new();
    for (name, value) in presigned.headers() {
        let name =
            reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| Error::Signing)?;
        let value = reqwest::header::HeaderValue::from_str(value).map_err(|_| Error::Signing)?;
        if name != reqwest::header::HOST {
            headers.append(name, value);
        }
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ReadRange;

    #[test]
    fn signing_origin_requires_exact_https_origin_shape() {
        for origin in [
            "http://objects.test",
            "https://objects.test/path",
            "https://objects.test?profile=approved",
            "https://fixture@objects.test",
            "https://objects.test#qualified",
        ] {
            let buckets = BucketNames::new("checklist-managed", "checklist-exports").unwrap();
            assert!(Signer::new(origin, "fixture", "fixture", "fixture", buckets).is_err());
        }
    }

    #[tokio::test]
    async fn exact_headers_are_signed() {
        let buckets = BucketNames::new("checklist-managed", "checklist-exports").unwrap();
        let signer = Signer::new(
            "https://objects.test",
            "us-east-1",
            "fixture",
            "public-fixture",
            buckets,
        )
        .unwrap();
        let id = Uuid::new_v4();
        let name =
            Locator::new("checklist-managed", &format!("staging/{id}/naïve + file")).unwrap();
        let put = signer
            .sign(
                id,
                1,
                name,
                Transfer::Put {
                    bytes: 420,
                    sha256: [0; 32],
                },
                Duration::from_secs(60),
            )
            .await
            .unwrap();
        assert_eq!(
            put.headers.get(GRANT_HEADER).unwrap(),
            id.to_string().as_str()
        );
        assert_eq!(put.headers.get("content-length").unwrap(), "420");
        assert!(put.url.path().ends_with("/na%C3%AFve%20%2B%20file"));
        let name = Locator::new("checklist-managed", "projects/p/shared/file/s/v1/abc").unwrap();
        let read = signer
            .sign(
                id,
                1,
                name.clone(),
                Transfer::Get {
                    range: Some(ReadRange::new(2, 4).unwrap()),
                },
                Duration::from_secs(10),
            )
            .await
            .unwrap();
        assert_eq!(read.headers.get("range").unwrap(), "bytes=2-4");
        assert!(
            signer
                .sign(
                    id,
                    1,
                    name,
                    Transfer::Get { range: None },
                    Duration::from_secs(301)
                )
                .await
                .is_err()
        );
    }
}
