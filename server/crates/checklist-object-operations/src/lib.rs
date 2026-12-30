//! S3-compatible object storage for Checklist.

pub mod backend;
pub mod backups;
pub mod portable_read;
pub mod reads;
pub mod uploads;
pub mod versions;

mod storage_error;
pub use storage_error::Error as StorageError;

pub mod s3 {
    use futures_util::TryStreamExt;
    use object_store::{ObjectStore, aws::AmazonS3Builder, path::Path};
    use reqwest::{Url, header::HeaderValue};

    pub use object_store::aws::AmazonS3 as Bucket;

    pub fn connect(
        endpoint: &str,
        region: &str,
        bucket: &str,
        access_key: &str,
        secret_key: &str,
    ) -> Result<Bucket, &'static str> {
        if !valid_bucket_name(bucket) {
            return Err("invalid CHECKLIST_S3_BUCKET");
        }

        for (value, error) in [
            (region, "invalid CHECKLIST_S3_REGION"),
            (access_key, "invalid CHECKLIST_S3_ACCESS_KEY"),
            (secret_key, "invalid CHECKLIST_S3_SECRET_KEY"),
        ] {
            validate_signing_header(value, error)?;
        }

        let endpoint = parse_s3_endpoint(endpoint)?;
        let _ = rustls::crypto::ring::default_provider().install_default();
        AmazonS3Builder::new()
            .with_endpoint(endpoint.as_str().trim_end_matches('/'))
            .with_region(region)
            .with_bucket_name(bucket)
            .with_access_key_id(access_key)
            .with_secret_access_key(secret_key)
            .with_allow_http(endpoint.scheme() == "http")
            .build()
            .map_err(|_| "invalid Checklist S3 configuration")
    }

    fn validate_signing_header(value: &str, error: &'static str) -> Result<(), &'static str> {
        // The SigV4 signer builds an Authorization header from the key ID and region.
        // Require plain HTTP header text and reject controls, including horizontal tab.
        let ok = !value.trim().is_empty()
            && !value.chars().any(char::is_control)
            && HeaderValue::from_str(value).is_ok_and(|h| h.to_str().is_ok());
        ok.then_some(()).ok_or(error)
    }

    fn parse_s3_endpoint(endpoint: &str) -> Result<Url, &'static str> {
        let endpoint = Url::parse(endpoint).map_err(|_| "invalid CHECKLIST_S3_ENDPOINT")?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || endpoint.host().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err("invalid CHECKLIST_S3_ENDPOINT");
        }
        Ok(endpoint)
    }

    fn valid_bucket_name(name: &str) -> bool {
        let is_alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        let bytes = name.as_bytes();
        if !(3..=63).contains(&bytes.len())
            || !is_alphanumeric(bytes[0])
            || !is_alphanumeric(bytes[bytes.len() - 1])
            || !bytes
                .iter()
                .all(|&byte| is_alphanumeric(byte) || matches!(byte, b'-' | b'.'))
            || name.contains("..")
        {
            return false;
        }

        // Reject IPv4-shaped names, including forms with leading zeros.
        !(bytes.iter().filter(|&&byte| byte == b'.').count() == 3
            && bytes
                .iter()
                .all(|&byte| byte.is_ascii_digit() || byte == b'.'))
    }

    pub async fn check(bucket: &Bucket) -> object_store::Result<()> {
        let prefix = Path::from("_checklist_readiness");
        bucket.list(Some(&prefix)).try_next().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::s3;

    #[test]
    fn rejects_invalid_endpoint() {
        assert!(s3::connect(":", "test-region", "test-bucket", "fixture", "fixture").is_err());
    }

    #[test]
    fn validates_bucket_names_before_building_the_client() {
        let connect = |bucket| {
            s3::connect(
                "http://127.0.0.1:3900",
                "us-east-1",
                bucket,
                "key",
                "secret",
            )
        };
        let too_long = "a".repeat(64);
        for invalid in [
            "abc\n",
            "a*b",
            "a?b",
            "ABC",
            "ab",
            &too_long,
            "192.168.0.1",
            "192.168.000.001",
            "a..b",
            "-abc",
            "abc.",
            "a\0b",
            "a_b",
            "abé",
        ] {
            assert_eq!(connect(invalid).err(), Some("invalid CHECKLIST_S3_BUCKET"));
        }

        let longest = "a".repeat(63);
        for valid in ["abc", "a.b-c9", "a.2.3.4", &longest] {
            assert!(connect(valid).is_ok());
        }
    }

    #[test]
    fn rejects_invalid_signing_values_without_echoing_them() {
        let endpoint = "http://127.0.0.1:8333";
        let bucket = "test-bucket";
        let region = "us-east-1";
        let key = "fixture";

        for invalid in [
            "",
            "  ",
            "fixture\nvalue",
            "fixture\rvalue",
            "fixture\tvalue",
            "fixture\0value",
            "fixture\u{7f}value",
            "fixturé",
        ] {
            assert_eq!(
                s3::connect(endpoint, invalid, bucket, key, key).err(),
                Some("invalid CHECKLIST_S3_REGION")
            );
            assert_eq!(
                s3::connect(endpoint, region, bucket, invalid, key).err(),
                Some("invalid CHECKLIST_S3_ACCESS_KEY")
            );
            assert_eq!(
                s3::connect(endpoint, region, bucket, key, invalid).err(),
                Some("invalid CHECKLIST_S3_SECRET_KEY")
            );
        }
    }
}
