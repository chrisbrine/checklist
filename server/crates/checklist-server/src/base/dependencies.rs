mod pool;
use super::settings::{PEM_BYTES, Settings, numeric_loopback, read_file, read_secret};
use axum::{body::HttpBody, http::header};
use futures_util::StreamExt;
use object_store::{
    ClientOptions, RetryConfig,
    aws::{AmazonS3, AmazonS3Builder},
    client::{
        HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse, HttpService,
    },
    list::{PaginatedListOptions, PaginatedListStore},
};
use reqwest::{Certificate, Client, Url, redirect::Policy};
use sqlx::{
    PgConnection, PgPool,
    postgres::{PgConnectOptions, PgSslMode},
};
use std::{env, io, sync::Arc, time::Duration};
const S3_PROBE_BYTES: usize = 16 * 1024;
type MigrationRow = (i64, Vec<u8>, bool);
pub(super) async fn database(settings: &Settings) -> Result<Arc<PgPool>, &'static str> {
    database_at(settings, settings.database_url()?).await
}
pub(super) async fn database_at(
    settings: &Settings,
    url: Url,
) -> Result<Arc<PgPool>, &'static str> {
    // SQLx snapshots these variables when parsing a URL. The service uses only
    // the configured endpoint, trust roots and startup options.
    const BLOCKED_ENV: [&str; 5] = [
        "PGHOSTADDR",
        "PGOPTIONS",
        "PGSSLROOTCERT",
        "PGSSLCERT",
        "PGSSLKEY",
    ];
    if BLOCKED_ENV
        .into_iter()
        .any(|name| env::var_os(name).is_some())
    {
        return Err("unmanaged PostgreSQL environment options");
    }
    let mut options = url
        .as_str()
        .parse::<PgConnectOptions>()
        .map_err(|_| "invalid database URL")?;
    if options.get_socket().is_some() {
        return Err("expected a TCP PostgreSQL endpoint");
    }
    let port = url.port().unwrap_or(5432);
    options = options.port(port);
    match settings.database_ca_file.as_deref() {
        Some(path) => {
            let pem = read_file(path, PEM_BYTES, false).map_err(|_| "invalid database CA file")?;
            parse_roots(&pem).map_err(|_| "invalid database CA file")?;
            options = options
                .ssl_mode(PgSslMode::VerifyFull)
                .ssl_root_cert_from_pem(pem);
        }
        None => {
            if !numeric_loopback(&url) {
                let address = settings
                    .compose_dependency(&url, "postgres", port)
                    .await?
                    .ok_or(
                        "a database CA file is required outside the private dependency network",
                    )?;
                options = options.hostaddr(address.ip());
            }
            options = options.ssl_mode(PgSslMode::Disable);
        }
    }
    let limit = if settings.identity_key_file.is_some() {
        28
    } else {
        8
    };
    Ok(pool::open(options, limit, Duration::from_secs(60)))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DatabaseReadiness {
    Writable,
    Schema,
    ReadOnly,
    Unavailable,
}
pub(super) async fn database_readiness(pool: &PgPool) -> DatabaseReadiness {
    match check_database(pool).await {
        Ok(state) => state,
        Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("42P01") => {
            DatabaseReadiness::Schema
        }
        Err(_) => DatabaseReadiness::Unavailable,
    }
}
async fn check_database(pool: &PgPool) -> Result<DatabaseReadiness, sqlx::Error> {
    let mut connection = pool.acquire().await?;
    if migration_ledger(&mut connection).await?.is_none() {
        return Ok(DatabaseReadiness::Schema);
    }
    let writable = sqlx::query_scalar::<_, bool>(
        "SELECT NOT pg_is_in_recovery()
             AND current_setting('transaction_read_only') = 'off'
             AND EXISTS (SELECT 1 FROM checklist.installation WHERE admission_mode = 'writable')",
    )
    .fetch_one(&mut *connection)
    .await?;
    Ok(if writable {
        DatabaseReadiness::Writable
    } else {
        DatabaseReadiness::ReadOnly
    })
}
pub(super) async fn migration_ledger(
    connection: &mut PgConnection,
) -> Result<Option<Vec<MigrationRow>>, sqlx::Error> {
    let expected = checklist_store_migrations::migrator()
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration());
    let found = sqlx::query_as::<_, MigrationRow>(
        "SELECT version, CASE WHEN octet_length(checksum) <= 128 THEN checksum ELSE ''::bytea END, success
         FROM public._sqlx_migrations ORDER BY version LIMIT $1",
    )
    .bind((expected.clone().count() + 1) as i64)
    .fetch_all(connection)
    .await?;
    let matches = found.len() == expected.clone().count()
        && expected
            .zip(&found)
            .all(|(m, (v, c, ok))| *ok && *v == m.version && c == m.checksum.as_ref());
    Ok(matches.then_some(found))
}
pub(super) async fn objects(settings: &Settings) -> Result<AmazonS3, &'static str> {
    object_client(settings, true).await
}
pub(super) async fn object_client(
    settings: &Settings,
    probe: bool,
) -> Result<AmazonS3, &'static str> {
    let endpoint = settings.object_url()?;
    let access = read_secret(&settings.s3_access_key_file, "invalid S3 access key file")?;
    let secret = read_secret(&settings.s3_secret_key_file, "invalid S3 secret key file")?;
    if !valid_bucket(&settings.s3_bucket) {
        return Err("invalid S3 bucket");
    }
    if [&settings.s3_region, &access, &secret]
        .into_iter()
        .any(|v| {
            v.trim().is_empty()
                || header::HeaderValue::from_str(v)
                    .ok()
                    .and_then(|h| h.to_str().ok().map(|_| ()))
                    .is_none()
        })
    {
        return Err("invalid S3 signing settings");
    }
    let client = object_transport(settings, &endpoint).await?;
    let client = HttpClient::new(client);
    let connector = if probe {
        ProbeConnector(HttpClient::new(BoundedProbeHttp(client)))
    } else {
        ProbeConnector(client)
    };
    AmazonS3Builder::new()
        .with_endpoint(endpoint.as_str().trim_end_matches('/'))
        .with_region(&settings.s3_region)
        .with_bucket_name(&settings.s3_bucket)
        .with_access_key_id(access)
        .with_secret_access_key(secret)
        .with_allow_http(endpoint.scheme() == "http")
        .with_retry(RetryConfig {
            max_retries: 0,
            ..RetryConfig::default()
        })
        .with_http_connector(connector)
        .build()
        .map_err(|_| "invalid S3 configuration")
}
async fn object_transport(
    settings: &Settings,
    endpoint: &reqwest::Url,
) -> Result<Client, &'static str> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .http1_only()
        .https_only(endpoint.scheme() == "https");
    if endpoint.scheme() == "http" && !numeric_loopback(endpoint) {
        let address = settings
            .compose_dependency(endpoint, "garage", endpoint.port().unwrap_or(80))
            .await?
            .ok_or("S3 HTTPS is required outside the private dependency network")?;
        client = client.resolve("garage", address);
    }
    if let Some(path) = settings.s3_ca_file.as_deref() {
        if endpoint.scheme() != "https" {
            return Err("an S3 CA file requires HTTPS");
        }
        let pem = read_file(path, PEM_BYTES, false).map_err(|_| "invalid S3 CA file")?;
        client = client.tls_certs_only(parse_roots(&pem).map_err(|_| "invalid S3 CA file")?);
    }
    client
        .build()
        .map_err(|_| "could not configure S3 transport")
}
fn parse_roots(pem: &[u8]) -> Result<Vec<Certificate>, &'static str> {
    let certs = Certificate::from_pem_bundle(pem).map_err(|_| "invalid CA bundle")?;
    (!certs.is_empty())
        .then_some(certs)
        .ok_or("invalid CA bundle")
}
fn valid_bucket(bucket: &str) -> bool {
    let label_byte = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    (3..=63).contains(&bucket.len())
        && !bucket.ends_with("-s3alias")
        && !(bucket
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
            && bucket.bytes().filter(|&byte| byte == b'.').count() == 3)
        && bucket.split('.').all(|label| {
            !label.starts_with("xn--")
                && label.bytes().next().is_some_and(label_byte)
                && label.bytes().last().is_some_and(label_byte)
                && label.bytes().all(|byte| label_byte(byte) || byte == b'-')
        })
}
pub(super) async fn object_readiness(objects: &AmazonS3) -> bool {
    let started = std::time::Instant::now();
    let opts = PaginatedListOptions {
        max_keys: Some(1),
        ..PaginatedListOptions::default()
    };
    let ok = objects
        .list_paginated(Some("_checklist_readiness"), opts)
        .await
        .is_ok();
    checklist_object_operations::backend::metrics::record_s3_op(
        checklist_object_operations::backend::metrics::S3Op::List,
        ok,
        started.elapsed(),
    );
    ok
}
#[derive(Debug)]
struct ProbeConnector(HttpClient);
impl HttpConnector for ProbeConnector {
    fn connect(&self, _options: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(self.0.clone())
    }
}
#[derive(Debug)]
struct BoundedProbeHttp(HttpClient);
#[async_trait::async_trait]
impl HttpService for BoundedProbeHttp {
    async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let (parts, body) = self.0.execute(request).await?.into_parts();
        let cap = S3_PROBE_BYTES;
        if body.size_hint().lower() > cap as u64 {
            return Err(probe_body_limit());
        }
        let mut bytes = Vec::with_capacity(cap);
        let mut stream = body.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if chunk.len() > cap - bytes.len() {
                return Err(probe_body_limit());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(HttpResponse::from_parts(parts, bytes.into()))
    }
}
fn probe_body_limit() -> HttpError {
    let err = io::Error::other("S3 readiness response exceeds limit");
    HttpError::new(HttpErrorKind::Decode, err)
}
