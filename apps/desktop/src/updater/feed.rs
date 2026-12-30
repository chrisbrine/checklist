use super::{
    manifest::{Artifact, GITEA, GITHUB, Manifest, Release},
    signature::{LIMIT, Pins, hex},
};
use anyhow::{Context, Result, bail, ensure};
use checklist_desktop_core::UpdateStream;
use reqwest::{Client, Response, header, redirect};
use ring::digest;
use serde::Deserialize;
use std::{fs::File, io::Write, path::Path, time::Duration};
use time::OffsetDateTime;

const API: &str = "https://api.github.com/repos/chrisbrine/checklist/releases";
pub const SOURCES: [&str; 2] = [GITEA, GITHUB];

#[derive(Deserialize)]
struct Listing {
    tag_name: String,
    assets: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    id: u64,
}

pub struct Feed<'a> {
    base: &'a str,
    client: Client,
    authorization: Option<header::HeaderValue>,
}

impl<'a> Feed<'a> {
    pub fn new(base: &'a str) -> Result<Self> {
        let (scheme, variable) = match base {
            GITEA => ("token", "CHECKLIST_UPDATE_GITEA_TOKEN"),
            GITHUB => ("Bearer", "CHECKLIST_UPDATE_GITHUB_TOKEN"),
            #[cfg(test)]
            url if url.starts_with("http://127.0.0.1:") => ("", ""),
            _ => bail!("unknown release provider"),
        };
        let token = std::env::var(variable).ok().filter(|s| !s.is_empty());
        let authorization = if let Some(value) = token {
            let mut header = header::HeaderValue::from_str(&format!("{scheme} {value}"))?;
            header.set_sensitive(true);
            Some(header)
        } else {
            None
        };
        let client = Client::builder()
            .user_agent("Checklist-desktop-updater")
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(180))
            .build()?;
        Ok(Self {
            base,
            client,
            authorization,
        })
    }

    async fn github(&self, tag: &str, name: &str) -> Result<String> {
        let auth = self
            .authorization
            .clone()
            .context("missing provider authorization")?;
        let response = self
            .client
            .get(format!("{API}/tags/{tag}"))
            .header(header::AUTHORIZATION, auth)
            .send()
            .await?;
        ensure!(response.status() == 200, "release lookup failed");
        let raw = collect(response, 4 * 1024 * 1024).await?;
        let listing: Listing = serde_json::from_slice(&raw)?;
        ensure!(listing.tag_name == tag, "incorrect release tag");
        let mut entries = listing.assets.iter().filter(|item| item.name == name);
        let id = entries.next().context("missing release asset")?.id;
        ensure!(
            id > 0 && entries.next().is_none(),
            "invalid release listing"
        );
        Ok(format!("{API}/assets/{id}"))
    }

    async fn response(&self, tag: &str, name: &str) -> Result<Response> {
        let mut url = if self.base == GITHUB && self.authorization.is_some() {
            self.github(tag, name).await?
        } else {
            format!("{}/{tag}/{name}", self.base)
        };
        for hop in 0..5 {
            let mut req = self
                .client
                .get(&url)
                .header(header::ACCEPT, "application/octet-stream");
            if hop == 0
                && let Some(auth) = &self.authorization
            {
                req = req.header(header::AUTHORIZATION, auth);
            }
            let response = req.send().await?;
            if response.status() == 200 {
                return Ok(response);
            }
            url = redirect_url(&response)?;
        }
        bail!("redirect limit exceeded")
    }

    async fn metadata(&self, tag: &str, name: &str) -> Result<Vec<u8>> {
        collect(self.response(tag, name).await?, LIMIT).await
    }

    pub async fn check(&self, stream: UpdateStream, pins: &Pins) -> Result<(Manifest, Release)> {
        let tag = format!("channel-{}", stream.as_str());
        let payload = self.metadata(&tag, &format!("{tag}.json")).await?;
        let detached = self.metadata(&tag, &format!("{tag}.json.sig")).await?;
        let (doc, release) =
            Manifest::verify(&payload, &detached, pins, stream, OffsetDateTime::now_utc())?;
        let sums = self.metadata(&doc.tag(), "SHA256SUMS").await?;
        ensure!(sums == doc.sums().as_bytes(), "incorrect checksum list");
        Ok((doc, release))
    }

    pub async fn download(&self, tag: &str, artifact: &Artifact, dest: &Path) -> Result<()> {
        ensure!(
            (1..=1 << 30).contains(&artifact.size_bytes),
            "invalid archive size"
        );
        let mut response = self.response(tag, &artifact.filename).await?;
        let mut output = File::create_new(dest)?;
        let mut hash = digest::Context::new(&digest::SHA256);
        let mut left = artifact.size_bytes;
        while let Some(chunk) = response.chunk().await? {
            left -= chunk.len() as i64;
            ensure!(left >= 0, "oversized download");
            output.write_all(&chunk)?;
            hash.update(&chunk);
        }
        ensure!(
            left == 0 && hash.finish().as_ref() == hex::<32>(&artifact.sha256)?,
            "archive mismatch"
        );
        output.sync_all()?;
        Ok(())
    }
}

async fn collect(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(chunk.len() <= limit - bytes.len(), "oversized metadata");
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn redirect_url(response: &Response) -> Result<String> {
    ensure!(
        matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308),
        "release unavailable"
    );
    let next = response
        .headers()
        .get(header::LOCATION)
        .context("missing location")?
        .to_str()?;
    let dest = reqwest::Url::parse(next)?;
    ensure!(
        dest.scheme() == "https" && dest.username().is_empty() && dest.password().is_none(),
        "unsafe redirect"
    );
    Ok(dest.into())
}
