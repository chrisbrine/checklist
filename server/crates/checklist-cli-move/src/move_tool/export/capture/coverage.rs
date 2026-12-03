use super::super::{Result, paths::parts, refusal, sqlite::Database};
use super::managed::object_row;
use serde_json::{Value, json};

/// The sealed Swift inventory supplies settlement and relocation evidence.
/// Check that it also covers the mandatory representations in the SQL rows.
pub(super) struct Coverage<'a>(pub(super) &'a Database<'a>);

pub(super) fn exists(db: &Database<'_>, sql: &str, key: &str) -> Result<bool> {
    let mut query = db.query(sql)?;
    query.bind(1, key)?;
    Ok(query.next()?.is_some())
}

impl Coverage<'_> {
    fn absence(&self, authority: &str) -> Result<Option<String>> {
        let mut row = self
            .0
            .query("SELECT reason FROM absences WHERE authority=?1 LIMIT 1")?;
        row.bind(1, authority)?;
        row.next()?.map(|row| Ok(row.text(0)?.into())).transpose()
    }

    fn require(
        &self,
        authority: &str,
        path: &str,
        facts: &Value,
        exclusions: &[&str],
    ) -> Result<()> {
        let mut found = self.0.query("SELECT o.descriptor,o.digest,o.size FROM present p JOIN objects o ON o.path=p.path WHERE p.authority=?1")?;
        found.bind(1, authority)?;
        if let Some(row) = found.next()? {
            let found = object_row(&row)?;
            let descriptor = &found.descriptor;
            let known_path = !path.starts_with('/');
            if (known_path && descriptor.relative_path != path)
                || facts["sha256"]
                    .as_str()
                    .is_some_and(|hash| hash != found.sha256)
                || facts["size"]
                    .as_u64()
                    .is_some_and(|size| size != found.size)
                || facts["kind"]
                    .as_str()
                    .is_some_and(|kind| kind != descriptor.kind)
                || facts["target"]
                    .as_str()
                    .is_some_and(|target| descriptor.link_target.as_deref() != Some(target))
            {
                return Err(refusal(
                    "managed representation disagrees with its SQLite reference",
                ));
            }
        } else if !self
            .absence(authority)?
            .as_deref()
            .is_some_and(|reason| exclusions.contains(&reason))
        {
            return Err(refusal(
                "required managed representation lacks capture or settlement evidence",
            ));
        }
        Ok(())
    }

    fn source_capture(&self, authority: &str, capture: &Value) -> Result<()> {
        let id = req_text(capture, "id")?;
        let path = req_text(capture, "snapshot_path")?;
        let Some(files) = capture["files"].as_array() else {
            return Err(refusal("missing source capture files"));
        };
        let outside = self.absence(authority)?.as_deref() == Some("outside_store_root")
            && path.starts_with('/');
        for file in files {
            let name = req_text(file, "path")?;
            if parts(name)?.is_empty() {
                return Err(refusal("empty captured path"));
            }
            let reference = format!("{authority}:{id}:{name}");
            if file["kind"] == "deleted" {
                self.require_deleted(&reference)?;
            } else if !outside {
                self.require(
                    &reference,
                    &format!("{path}/{name}"),
                    file,
                    &["managed_file_loss", "evidence_cleaned"],
                )?;
            }
        }
        Ok(())
    }

    fn require_deleted(&self, reference: &str) -> Result<()> {
        if self.absence(reference)?.as_deref() == Some("captured_deleted") {
            Ok(())
        } else {
            Err(refusal(
                "deleted source file lacks its captured disposition",
            ))
        }
    }
}

pub(super) fn verify_managed_coverage(db: &Database<'_>, coverage: &Coverage<'_>) -> Result<()> {
    let mut rows = db.query("SELECT type,id,data FROM records
        INDEXED BY sqlite_autoindex_records_1 WHERE type IN ('attachment','project','source_execution','source_capture','manifest') ORDER BY id")?;
    while let Some(row) = rows.next()? {
        let family = row.text(0)?;
        let id = row.text(1)?;
        let data = super::super::projection::parse(row.text(2)?)?;
        let authority = format!("{family}:{id}");
        let check = match family {
            "attachment" => check_attachment(coverage, &authority, &data),
            "project" if data.get("icon_path").is_some() || data.get("icon_asset").is_some() => {
                coverage.require(
                    &format!("{authority}:icon"),
                    req_text(&data, "icon_path")?,
                    &data["icon_asset"],
                    &["outside_store_root", "managed_file_loss"],
                )
            }
            "source_execution" if data.get("output_path").is_some() => coverage.require(
                &format!("{authority}:output"),
                req_text(&data, "output_path")?,
                &json!({"sha256":data["output_sha256"]}),
                &["outside_store_root", "managed_file_loss"],
            ),
            "source_capture" => coverage.source_capture(&authority, &data),
            "manifest" if data["evidence"].get("source_capture").is_some() => {
                coverage.source_capture(&authority, &data["evidence"]["source_capture"])
            }
            _ => Ok(()),
        };
        check.map_err(|error| {
            super::super::scoped(family, id, &super::super::public_error(error.as_ref()))
        })?;
    }
    Ok(())
}

fn check_attachment(coverage: &Coverage<'_>, authority: &str, data: &Value) -> Result<()> {
    match data["mode"].as_str() {
        Some("external_reference")
            if exists(
                coverage.0,
                "SELECT 1 FROM external WHERE authority=?1",
                authority,
            )? =>
        {
            return Ok(());
        }
        Some("managed") => (),
        _ => {
            return Err(refusal(
                "attachment has no recognized captured representation",
            ));
        }
    }
    let original = format!("{authority}:original");
    let availability = req_text(data, "availability")?;
    if availability == "available"
        || exists(
            coverage.0,
            "SELECT 1 FROM present WHERE authority=?1",
            &original,
        )?
    {
        let path = req_text(data, "path")?;
        let allowed_absences = if path.starts_with('/') {
            &[
                "outside_store_root",
                "managed_file_loss",
                "evidence_cleaned",
            ][..]
        } else {
            &["managed_file_loss", "evidence_cleaned"][..]
        };
        coverage.require(
            &original,
            path,
            &json!({"sha256":data["sha256"],"size":data["size"]}),
            allowed_absences,
        )?;
    } else if coverage.absence(authority)?.as_deref() != Some(availability) {
        return Err(refusal("attachment absence lacks its captured disposition"));
    }
    if data.get("preview_path").is_some() {
        coverage.require(
            &format!("{authority}:preview"),
            req_text(data, "preview_path")?,
            &Value::Null,
            &[
                "outside_store_root",
                "managed_file_loss",
                "evidence_cleaned",
            ],
        )?;
    }
    Ok(())
}

fn req_text<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    data[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| refusal(format!("missing managed {key}")))
}
