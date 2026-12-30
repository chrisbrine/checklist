use super::signature::{self, Pins, canonical, hex};
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::UpdateStream;
use checklist_domain::identity::Digest;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

pub const GITEA: &str = "https://git.nalgrove.home.arpa/chris/checklist/releases/download";
pub const GITHUB: &str = "https://github.com/chrisbrine/checklist/releases/download";
pub const MAC: &str = "darwin-universal";
pub const WINDOWS: &str = "windows-amd64";
pub const LINUX: &str = "linux-amd64";
const CLIENTS: &[&str] = &["linux-amd64-musl", MAC, WINDOWS];
const INVENTORY: &[(&str, &[&str])] = &[
    ("cli", CLIENTS),
    ("relay", CLIENTS),
    ("desktop", &[LINUX, MAC, WINDOWS]),
    ("server-bundle", &[LINUX]),
    ("web-bundle", &["any"]),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provider {
    id: String,
    base_url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub filename: String,
    pub size_bytes: i64,
    pub sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    schema_version: u8,
    pub stream: UpdateStream,
    pub version: String,
    sequence: i64,
    commit_sha: String,
    published_at: String,
    expires_at: String,
    min_server_schema_migration: String,
    signing_key_id: String,
    providers: [Provider; 2],
    artifacts: BTreeMap<String, BTreeMap<String, Artifact>>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub stream: UpdateStream,
    pub version: String,
    pub sequence: i64,
    pub digest: String,
}

pub fn timestamp(value: &str) -> Result<OffsetDateTime> {
    ensure!(
        value.len() == 20 && value.ends_with('Z') && value.as_bytes()[10] == b'T',
        "invalid timestamp"
    );
    let instant = OffsetDateTime::parse(value, &Rfc3339)?;
    ensure!(
        instant.year() > 0 && instant.nanosecond() == 0,
        "invalid instant"
    );
    Ok(instant)
}

fn decimal(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_digit())
}

fn base(input: &str) -> Result<[u32; 3]> {
    let mut numbers = [0; 3];
    let mut parts = input.split('.');
    for n in &mut numbers {
        let part = parts.next().context("incomplete version")?;
        ensure!(part.len() <= 9, "bad version");
        *n = part.parse()?;
        ensure!(n.to_string() == part, "bad version number");
    }
    ensure!(parts.next().is_none(), "bad version");
    Ok(numbers)
}

impl Release {
    fn order(&self) -> Result<([u32; 3], u32, i64)> {
        let (prefix, suffix) = self.version.split_once('-').context("invalid version")?;
        let mut fields = suffix.split('.');
        ensure!(
            fields.next() == Some(self.stream.as_str()),
            "incorrect version stream"
        );
        let date = fields.next().context("missing date")?;
        ensure!(
            decimal(date, 8) && self.sequence > 0,
            "invalid date or sequence"
        );
        ensure!(
            fields.next() == Some(self.sequence.to_string().as_str()) && fields.next().is_none(),
            "incorrect version sequence"
        );
        Ok((base(prefix)?, date.parse()?, self.sequence))
    }

    pub fn advances(&self, floor: Option<&Self>) -> Result<()> {
        if let Some(old) = floor {
            ensure!(
                self.stream == old.stream && self.sequence > old.sequence,
                "release replay"
            );
            ensure!(self.order()? > old.order()?, "version downgrade");
        }
        Ok(())
    }
}

impl Manifest {
    pub fn valid_until(&self) -> Result<i64> {
        Ok(timestamp(&self.expires_at)?.unix_timestamp())
    }
    pub fn verify(
        payload: &[u8],
        detached: &[u8],
        pins: &Pins,
        stream: UpdateStream,
        now: OffsetDateTime,
    ) -> Result<(Self, Release)> {
        let doc: Self = canonical(payload)?;
        signature::verify(payload, detached, pins, &doc.signing_key_id)?;
        ensure!(
            doc.schema_version == 1 && doc.stream == stream,
            "wrong schema or stream"
        );
        let published = timestamp(&doc.published_at)?;
        let expires = timestamp(&doc.expires_at)?;
        ensure!(
            published <= now && now < expires && expires - published <= Duration::days(30),
            "invalid release lifetime"
        );
        hex::<20>(&doc.commit_sha)?;
        ensure!(
            decimal(&doc.min_server_schema_migration, 6),
            "invalid schema floor"
        );
        doc.inventory()?;
        let release = Release {
            stream,
            version: doc.version.clone(),
            sequence: doc.sequence,
            digest: Digest::hash(payload).to_string(),
        };
        let date = published.year() as u32 * 10000
            + published.month() as u32 * 100
            + published.day() as u32;
        ensure!(release.order()?.1 == date, "wrong publication date");
        Ok((doc, release))
    }

    fn inventory(&self) -> Result<()> {
        for (provider, (id, url)) in self
            .providers
            .iter()
            .zip([("gitea", GITEA), ("github", GITHUB)])
        {
            ensure!(
                provider.id == id && provider.base_url == url,
                "unexpected provider"
            );
        }
        ensure!(
            self.artifacts.len() == INVENTORY.len(),
            "unexpected components"
        );
        for &(name, platforms) in INVENTORY {
            let files = self.artifacts.get(name).context("missing component")?;
            ensure!(files.len() == platforms.len(), "unexpected targets");
            for &target in platforms {
                let row = files.get(target).context("missing target")?;
                let suffix = if target == WINDOWS { "zip" } else { "tar.gz" };
                ensure!(
                    row.filename == format!("{name}-{target}.{suffix}") && row.size_bytes > 0,
                    "bad artifact record"
                );
                hex::<32>(&row.sha256)?;
            }
        }
        Ok(())
    }

    pub fn compatible(&self, schema: &str) -> Result<()> {
        ensure!(
            decimal(schema, 6) && schema >= self.min_server_schema_migration.as_str(),
            "server upgrade required"
        );
        Ok(())
    }

    pub fn tag(&self) -> String {
        format!("{}-{}", self.stream.as_str(), self.version)
    }

    pub fn artifact(&self, component: &str, platform: &str) -> Result<&Artifact> {
        self.artifacts
            .get(component)
            .and_then(|m| m.get(platform))
            .context("unsupported target")
    }

    pub fn sums(&self) -> String {
        let mut rows: Vec<_> = self
            .artifacts
            .values()
            .flat_map(|files| files.values())
            .map(|row| format!("{}  {}\n", row.sha256, row.filename))
            .collect();
        rows.sort_unstable();
        rows.concat()
    }
}
