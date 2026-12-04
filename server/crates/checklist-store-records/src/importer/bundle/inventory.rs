use super::{Bundle, Error, Family, Managed, Result, relpath};
use std::collections::BTreeSet;

const EMPTY_DIGEST: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

impl Managed {
    pub(in crate::importer) fn staging_only(&self) -> bool {
        self.source.family == "metadata"
            || (self.source.family == "storage_job"
                && matches!(
                    self.source.representation.as_str(),
                    "pending_deletion"
                        | "stage:original"
                        | "stage:preview"
                        | "final:preview"
                        | "uncommitted_recovery:original"
                        | "uncommitted_recovery:preview"
                ))
    }
}

impl Bundle {
    pub(super) fn check_inventory(&self) -> Result<()> {
        let mut named_files = BTreeSet::new();
        self.check_families(&mut named_files)?;
        self.check_managed(&mut named_files)?;
        if named_files.len() != self.files.len() {
            return Err(Error::Invalid("unreferenced bundle file"));
        }
        Ok(())
    }

    fn check_families<'a>(&'a self, named_files: &mut BTreeSet<&'a str>) -> Result<()> {
        let registered: BTreeSet<_> = include_str!("../families.txt").split_whitespace().collect();
        let mut remaining = registered.clone();
        let mut families = BTreeSet::new();
        for family in &self.families {
            if !families.insert((family.table.as_str(), family.label.as_str())) {
                return Err(Error::Invalid("duplicate family"));
            }
            self.check_family(family, &mut remaining, named_files)?;
        }
        if !remaining.is_empty()
            || !families.contains(&("events", "events"))
            || !families.contains(&("sqlite_sequence", "events"))
            || !families.contains(&("cursors", "excluded"))
        {
            return Err(Error::Invalid("incomplete family inventory"));
        }
        Ok(())
    }

    fn check_family<'a>(
        &self,
        family: &'a Family,
        remaining: &mut BTreeSet<&str>,
        named_files: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        match (family.table.as_str(), family.label.as_str()) {
            ("records", label) if remaining.remove(label) => {}
            ("commands", label) if disposition(label) && label != "excluded" => {}
            ("metadata", label)
                if include_str!("../metadata.txt")
                    .split_whitespace()
                    .any(|name| name == label) => {}
            ("events" | "sqlite_sequence", "events") | ("cursors", "excluded") => {}
            _ => return Err(Error::Invalid("unknown family")),
        }
        for (state, count) in &family.counts {
            if !disposition(state) || *count <= 0 {
                return Err(Error::Invalid("family disposition/count"));
            }
        }
        let count = family.count()?;
        if let Some(path) = &family.path {
            self.check_family_file(family, path, count, named_files)?;
        } else if (family.table == "events" && self.event_head != 0)
            || (family.table == "sqlite_sequence" && self.high_water != 0)
            || (count != 0 && family.table != "cursors")
            || (family.table == "cursors" && family.counts.keys().any(|key| key != "excluded"))
            || family.sha256 != EMPTY_DIGEST
        {
            return Err(Error::Invalid("nonempty family without a stream"));
        }
        Ok(())
    }

    fn check_family_file<'a>(
        &self,
        family: &Family,
        path: &'a str,
        count: i64,
        named_files: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        let expected = format!(
            "records/{}--{}.ndjson",
            family.table,
            family.label.trim_end_matches(':')
        );
        let blob = self
            .files
            .get(path)
            .ok_or(Error::Invalid("missing family file"))?;
        if path != expected
            || family.table == "cursors"
            || blob.record_count != count
            || count == 0
            || blob.sha256 != family.sha256
            || !named_files.insert(path)
        {
            return Err(Error::Invalid("family/file mismatch"));
        }
        Ok(())
    }

    fn check_managed<'a>(&'a self, named_files: &mut BTreeSet<&'a str>) -> Result<()> {
        let mut seen_refs = BTreeSet::new();
        for item in &self.managed {
            let source = &item.source;
            let deletion_path = match (source.family.as_str(), source.representation.as_str()) {
                ("storage_job", "pending_deletion") => item.source_locator.as_deref(),
                _ => None,
            };
            if source.family.is_empty()
                || source.source_ref.is_empty()
                || (source.ticket_id.is_some() && source.project_id.is_none())
                || !seen_refs.insert((
                    &source.family,
                    &source.source_ref,
                    &source.representation,
                    &source.project_id,
                    &source.ticket_id,
                    deletion_path,
                ))
            {
                return Err(Error::Invalid("invalid or duplicate managed reference"));
            }
            match item.state.as_str() {
                "captured" => {
                    named_files.insert(self.check_captured(item)?);
                }
                "cleaned" | "settled_missing" | "excluded" | "external_reference" => {
                    check_unavailable(item)?;
                }
                _ => return Err(Error::Invalid("managed state")),
            }
        }
        Ok(())
    }

    fn check_captured<'a>(&self, item: &'a Managed) -> Result<&'a str> {
        let path = item
            .locator
            .as_deref()
            .ok_or(Error::Invalid("managed locator"))?;
        let blob = self
            .files
            .get(path)
            .ok_or(Error::Invalid("missing managed file"))?;
        if item.source.representation.is_empty()
            || path != format!("managed/{}", blob.sha256)
            || blob.record_count != 0
            || item.bytes.as_deref() != Some(blob.bytes.as_str())
            || item.sha256.as_deref() != Some(blob.sha256.as_str())
            || !matches!(item.kind.as_deref(), Some("file" | "symlink"))
            || item.executable.is_none()
            || item.reason.is_some()
            || !item.source_locator.as_deref().is_some_and(relpath)
        {
            return Err(Error::Invalid("managed reference/file mismatch"));
        }
        Ok(path)
    }
}

fn check_unavailable(item: &Managed) -> Result<()> {
    if item.locator.is_some()
        || item.bytes.is_some()
        || item.sha256.is_some()
        || item.kind.is_some()
        || item.source_locator.is_some()
        || item.executable.is_some()
        || (item.state == "external_reference") != item.reason.is_none()
    {
        return Err(Error::Invalid("unavailable reference contains a locator"));
    }
    Ok(())
}

fn disposition(state: &str) -> bool {
    matches!(
        state,
        "retained" | "redacted" | "excluded" | "tombstoned" | "status_only"
    )
}
