use super::super::{Result, refusal, sha256};
use super::super::{
    inventory::{self, Object},
    paths::{Directory, c_name, hash_stream, parts},
    sqlite::{Database, Row, Rows},
};
use super::{
    Capture, ManagedReference,
    authority::{Authorities, validate_link_text},
    coverage::{Coverage, verify_managed_coverage},
    is_digest,
};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    io::{self, BufReader, Read, Seek},
};

impl Capture {
    pub(in super::super) fn managed(
        &self,
        db: &Database<'_>,
        index: &Database<'_>,
        out: &Directory,
    ) -> Result<()> {
        let mut input = &self.manifest_file.file;
        let manifest_len = input.metadata()?.len();
        if manifest_len > checklist_move_json::limits::get("capture_manifest_bytes") as u64 {
            return Err(refusal("capture manifest exceeds its bound"));
        }
        self.manifest_file.check()?;
        input.rewind()?;
        inventory::stage(
            index,
            BufReader::new(input.take(manifest_len)),
            self.manifest.format,
        )?;
        self.manifest_file.check()?;
        let coverage = Coverage(index);
        verify_managed_coverage(db, &coverage)?;
        let managed = out.subdir(c"managed")?;
        index.execute(c"BEGIN")?;
        let mut inventory = index.query("INSERT INTO inventory VALUES (?1,?2)")?;
        let mut objects = index.query("SELECT item.descriptor,item.digest,item.size,
            item.path=(SELECT first.path FROM objects first WHERE first.digest=item.digest ORDER BY first.path LIMIT 1)
            FROM objects item ORDER BY item.path")?;
        let mut authorities = Authorities::new(db);
        record_missing_paths(&mut authorities, index)?;
        while let Some(row) = objects.next()? {
            self.write_object(&mut authorities, index, &managed, &mut inventory, &row)?;
        }
        write_unavailable(&mut authorities, index, &mut inventory)?;
        index.execute(c"COMMIT")?;
        managed.sync()
    }

    fn write_object(
        &self,
        authorities: &mut Authorities<'_, '_>,
        index: &Database<'_>,
        managed: &Directory,
        inventory: &mut Rows<'_>,
        row: &Row<'_>,
    ) -> Result<()> {
        let object = object_row(row)?;
        validate_object(&object, index)?;
        let descriptor = &object.descriptor;
        let path = &descriptor.relative_path;
        let mut owners =
            index.query("SELECT authority FROM authorities WHERE path=?1 ORDER BY ordinal")?;
        owners.bind(1, path)?;
        let source = format!("managed/{path}");
        let destination = (row.integer(3)? == 1)
            .then(|| managed.create(&c_name(&object.sha256)?))
            .transpose()?;
        let digest = if let Some(link) = &descriptor.link_target {
            let bytes = self.root.link(&source, link.as_bytes())?;
            copy_managed(bytes.as_slice(), destination.as_ref(), object.size)?
        } else {
            let input = self.root.regular(&source)?;
            let digest = copy_managed(&input.file, destination.as_ref(), object.size)?;
            input.check()?;
            digest
        };
        if digest != object.sha256 {
            let authority = owners
                .next()?
                .ok_or_else(|| refusal("missing managed descriptor authority"))?;
            return Err(refusal(format!(
                "managed content digest differs for reference {}",
                serde_json::to_string(&authorities.reference(authority.text(0)?)?.source_ref)?
            )));
        }
        if let Some(destination) = destination {
            destination.sync_all()?;
        }
        let locator = format!("managed/{}", object.sha256);
        let bytes = object.size.to_string();
        while let Some(authority) = owners.next()? {
            let source = authorities.reference(authority.text(0)?)?;
            write_inventory(
                inventory,
                &source,
                Some(path),
                &Captured {
                    source: &source,
                    state: "captured",
                    source_locator: path,
                    kind: &descriptor.kind,
                    executable: descriptor.executable,
                    bytes: &bytes,
                    sha256: &object.sha256,
                    locator: &locator,
                },
            )?;
        }
        Ok(())
    }
}

fn record_missing_paths(authorities: &mut Authorities<'_, '_>, index: &Database<'_>) -> Result<()> {
    let mut absences = index.query("SELECT authority,reason FROM absences ORDER BY id")?;
    let mut missing = index.query("INSERT OR IGNORE INTO missing_paths VALUES (?1,?2)")?;
    while let Some(row) = absences.next()? {
        if matches!(row.text(1)?, "managed_file_loss" | "evidence_cleaned")
            && let Some((path, target)) = authorities.absent_path(row.text(0)?)?
        {
            missing.bind(1, &path)?;
            missing.bind(2, &target)?;
            missing.run()?;
            if missing_target(index, &path)?.as_deref() != Some(&target) {
                return Err(refusal("contradictory settled capture paths"));
            }
        }
    }
    Ok(())
}

fn write_unavailable(
    authorities: &mut Authorities<'_, '_>,
    index: &Database<'_>,
    inventory: &mut Rows<'_>,
) -> Result<()> {
    let mut absences = index.query("SELECT authority,reason FROM absences ORDER BY id")?;
    while let Some(row) = absences.next()? {
        let reason = row.text(1)?;
        let source = authorities.reference(row.text(0)?)?;
        write_inventory(
            inventory,
            &source,
            None,
            &Unavailable {
                source: &source,
                state: absence_state(reason)?,
                reason: Some(reason),
                locator: (),
                bytes: (),
                sha256: (),
            },
        )?;
    }
    let mut external = index.query("SELECT authority FROM external ORDER BY id")?;
    while let Some(row) = external.next()? {
        let source = authorities.reference(row.text(0)?)?;
        write_inventory(
            inventory,
            &source,
            None,
            &Unavailable {
                source: &source,
                state: "external_reference",
                reason: None,
                locator: (),
                bytes: (),
                sha256: (),
            },
        )?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Captured<'a> {
    source: &'a ManagedReference,
    state: &'static str,
    source_locator: &'a str,
    kind: &'a str,
    executable: bool,
    bytes: &'a str,
    sha256: &'a str,
    locator: &'a str,
}

#[derive(Serialize)]
struct Unavailable<'a> {
    source: &'a ManagedReference,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    locator: (),
    bytes: (),
    sha256: (),
}

fn write_inventory(
    insert: &mut Rows<'_>,
    source: &ManagedReference,
    locator: Option<&str>,
    value: &impl Serialize,
) -> Result<()> {
    let identity = checklist_move_json::inventory::managed_key(source, locator)?;
    insert.bind(1, &identity)?;
    insert.bind(2, &serde_jcs::to_string(value)?)?;
    insert.run()
}

fn copy_managed(
    input: impl Read,
    destination: Option<&std::fs::File>,
    size: u64,
) -> Result<String> {
    match destination {
        Some(file) => hash_stream(input, file, size),
        None => hash_stream(input, io::sink(), size),
    }
}

pub(super) fn object_row(row: &Row<'_>) -> Result<Object> {
    Ok(Object {
        descriptor: serde_json::from_str(row.text(0)?)?,
        sha256: row.text(1)?.into(),
        size: row.text(2)?.parse()?,
    })
}

fn absence_state(reason: &str) -> Result<&'static str> {
    match reason {
        "captured_deleted" | "evidence_cleaned" | "original_cleaned" => Ok("cleaned"),
        "managed_file_loss"
        | "original_missing"
        | "unavailable"
        | "damaged"
        | "original_cleanup_pending"
        | "deletion_object_absent" => Ok("settled_missing"),
        "outside_store_root"
        | "output_not_recorded"
        | "rebuildable_source_build_cache"
        | "uncommitted_media_capture_staging_excluded"
        | "pending_not_materialized" => Ok("excluded"),
        _ => Err(refusal("unknown managed absence reason")),
    }
}

fn validate_object(object: &Object, index: &Database<'_>) -> Result<()> {
    let d = &object.descriptor;
    if !is_digest(&object.sha256)
        || d.expected_sha256
            .as_ref()
            .is_some_and(|sha| *sha != object.sha256)
        || d.expected_size.is_some_and(|n| n != object.size)
    {
        return Err(refusal("managed descriptor and content inventory disagree"));
    }
    match (d.kind.as_str(), &d.link_target) {
        ("file", None) => Ok(()),
        ("symlink", Some(_)) if !d.executable => validate_link(&d.relative_path, index),
        _ => Err(refusal("unexpected managed descriptor type")),
    }
}

fn validate_link(initial: &str, index: &Database<'_>) -> Result<()> {
    validate_link_chain(initial, |path| next_link(index, path))
}

fn validate_link_chain(
    initial: &str,
    mut link: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<()> {
    let base: Vec<_> = initial.split('/').take(4).collect();
    if !matches!(base.as_slice(), ["source-captures", _, _, "source"]) {
        return Err(refusal("captured links must stay within a source capture"));
    }
    let mut path = initial.to_owned();
    let mut visited = BTreeSet::new();
    for _ in 0..=32 {
        if !visited.insert(path.clone()) {
            return Err(refusal("captured link cycle"));
        }
        let Some(target) = link(&path)? else {
            return Ok(());
        };
        let mut components: Vec<_> = path.split('/').collect();
        components.pop();
        for component in target.split('/') {
            match component {
                "" | "." => {}
                ".." if components.len() > base.len() => {
                    components.pop();
                }
                ".." => return Err(refusal("captured link escapes its capture")),
                other => components.push(other),
            }
        }
        if components.len() <= base.len() || !components.starts_with(&base) {
            return Err(refusal("captured link escapes its capture"));
        }
        path = components.join("/");
        parts(&path)?;
    }
    Err(refusal("captured link chain exceeds 32 hops"))
}

fn missing_target(index: &Database<'_>, path: &str) -> Result<Option<String>> {
    let mut missing = index.query("SELECT target FROM missing_paths WHERE path=?1")?;
    missing.bind(1, path)?;
    missing
        .next()?
        .map(|row| Ok(row.text(0)?.to_owned()))
        .transpose()
}

fn next_link(index: &Database<'_>, path: &str) -> Result<Option<String>> {
    let mut query = index.query("SELECT descriptor,digest,size FROM objects WHERE path=?1")?;
    query.bind(1, path)?;
    let Some(row) = query.next()? else {
        return missing_target(index, path)?
            .map(|target| (!target.is_empty()).then_some(target))
            .ok_or_else(|| refusal("captured link target is not in the verified inventory"));
    };
    let item = object_row(&row)?;
    if item.descriptor.kind == "file" {
        return Ok(None);
    }
    let target = item
        .descriptor
        .link_target
        .ok_or_else(|| refusal("missing captured link text"))?;
    validate_link_text(&target)?;
    if target.len() as u64 != item.size
        || item.descriptor.expected_sha256.as_deref() != Some(&item.sha256)
        || sha256(target.as_bytes()) != item.sha256
    {
        return Err(refusal("captured link text differs from its sealed bytes"));
    }
    Ok(Some(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_links_follow_settled_missing_intermediates_to_a_known_terminal() {
        let initial = "source-captures/project/capture/source/retained";
        let complete = |path: &str| match path.rsplit('/').next() {
            Some("retained") => Ok(Some("omitted".into())),
            Some("omitted") => Ok(Some("leaf".into())),
            Some("leaf") => Ok(None),
            _ => Err(refusal("unknown capture descriptor")),
        };
        validate_link_chain(initial, complete).unwrap();
        for invalid in ["retained", "../other-capture", "unknown"] {
            let changed = |path: &str| match path.rsplit('/').next() {
                Some("omitted") => Ok(Some(invalid.into())),
                _ => complete(path),
            };
            assert!(validate_link_chain(initial, changed).is_err());
        }
    }
}
