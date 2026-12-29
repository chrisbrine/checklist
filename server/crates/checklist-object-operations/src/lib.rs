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
    use checklist_store_media_inspection::s3_key;
    use futures_util::TryStreamExt;
    use object_store::{ObjectStore, path::Path};
    use reqwest::Url;

    pub use object_store::aws::AmazonS3 as Bucket;

    pub fn connect(
        endpoint: &str,
        region: &str,
        bucket: &str,
        access_key: &str,
        secret_key: &str,
    ) -> Result<Bucket, &'static str> {
        let ep = Url::parse(endpoint).map_err(|_| "invalid CHECKLIST_S3_ENDPOINT")?;
        if !matches!(ep.scheme(), "http" | "https")
            || ep.host().is_none()
            || !ep.username().is_empty()
            || ep.password().is_some()
            || ep.query().is_some()
            || ep.fragment().is_some()
        {
            return Err("invalid CHECKLIST_S3_ENDPOINT");
        }
        s3_key::build_s3_bucket(
            (ep.as_str().trim_end_matches('/'), ep.scheme() == "http"),
            region,
            bucket,
            access_key,
            secret_key,
        )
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
