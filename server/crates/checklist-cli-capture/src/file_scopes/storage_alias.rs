//! A whole-volume move can preserve paths but change the kernel identity.
//! The root broker pins a single optional mapping for its entire lifetime.
use super::ResolvedScopes;
use checklist_domain::authority::fleet_workspace_storage;
use serde::Deserialize;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::OnceLock,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Alias {
    observed: String,
    reserved: String,
}

fn unavailable() -> io::Error {
    io::Error::other("FILE_SCOPE_STORAGE_UNAVAILABLE")
}

pub(super) fn apply(scopes: &mut ResolvedScopes) -> io::Result<()> {
    static RULE: OnceLock<io::Result<Option<Alias>>> = OnceLock::new();
    let rule = RULE.get_or_init(|| load(Path::new("/etc/checklist-container-host")));
    if let Some(alias) = rule.as_ref().map_err(|_| unavailable())? {
        translate(alias, scopes)?;
    }
    Ok(())
}

fn load(dir: &Path) -> io::Result<Option<Alias>> {
    let parent = match dir.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    if !parent.is_dir() || parent.uid() != 0 || parent.mode() & 0o022 != 0 {
        return Err(unavailable());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("storage-alias.json"));
    match file {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
        Ok(file) => trusted(file).map(Some),
    }
}

fn trusted(file: File) -> io::Result<Alias> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o7777 != 0o600 || meta.nlink() != 1 {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    file.take(1025).read_to_end(&mut bytes)?;
    parse(&bytes)
}

fn parse(bytes: &[u8]) -> io::Result<Alias> {
    if bytes.len() > 1024 {
        return Err(unavailable());
    }
    let rule: Alias = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
    if !fleet_workspace_storage(&rule.observed)
        || !fleet_workspace_storage(&rule.reserved)
        || rule.observed == rule.reserved
    {
        return Err(unavailable());
    }
    Ok(rule)
}

fn translate(rule: &Alias, scopes: &mut ResolvedScopes) -> io::Result<()> {
    if scopes.files.iter().any(|f| f.storage_id != scopes.storage) {
        return Err(unavailable());
    }
    if scopes.storage == rule.observed {
        scopes.storage.clone_from(&rule.reserved);
        for file in &mut scopes.files {
            file.storage_id.clone_from(&rule.reserved);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_domain::authority::{Access, FileScope, filesystem_storage_id, overlaps};

    const OLD: &str = "fleet-ext4-0011223344556677";

    fn scope(id: &str, path: &str) -> FileScope {
        FileScope {
            storage_id: id.into(),
            canonical_path: path.into(),
            declared_path: path.into(),
            access: Access::Write,
        }
    }

    #[test]
    fn migrated_volume_contends_with_old_writers_and_matches_frozen_files() {
        let observed = filesystem_storage_id(b"replacement");
        let rule =
            parse(format!(r#"{{"observed":"{observed}","reserved":"{OLD}"}}"#).as_bytes()).unwrap();
        let mut report = ResolvedScopes {
            root: "/w".into(),
            storage: observed.clone(),
            files: vec![scope(&observed, "/w/src/file"), scope(&observed, "/w/doc")],
        };
        translate(&rule, &mut report).unwrap();
        assert_eq!(report.storage, OLD);
        assert_eq!(report.root, "/w");
        assert_eq!(
            report.files,
            [scope(OLD, "/w/src/file"), scope(OLD, "/w/doc")]
        );
        assert!(overlaps(&report.files[0].canonical_path, "/w/src"));
        report.storage = filesystem_storage_id(b"other");
        assert!(translate(&rule, &mut report).is_err());
        report.files = vec![scope(&report.storage, "/w/src")];
        translate(&rule, &mut report).unwrap();
        assert_ne!(report.storage, OLD);
        assert_eq!(report.storage, report.files[0].storage_id);
    }

    #[test]
    fn untrusted_or_ambiguous_storage_aliases_fail_closed() {
        assert!(trusted(File::open(".").unwrap()).is_err());
        for bytes in [
            format!(r#"{{"observed":"{OLD}","reserved":"{OLD}"}}"#),
            format!(r#"{{"observed":"*","reserved":"{OLD}"}}"#),
            format!(r#"{{"observed":"{OLD}","reserved":"invalid"}}"#),
            format!(r#"{{"observed":"{OLD}","reserved":"{OLD}","observed":"{OLD}"}}"#),
            " ".repeat(1025),
        ] {
            assert!(parse(bytes.as_bytes()).is_err());
        }
    }
}
