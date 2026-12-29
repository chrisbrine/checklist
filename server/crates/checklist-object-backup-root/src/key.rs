use super::{Error, Res};
use std::ffi::CString;
use uuid::Uuid;

pub(crate) struct BackupKey {
    pub(crate) parents: Vec<CString>,
    pub(crate) name: CString,
    pub(crate) pending: CString,
}

impl BackupKey {
    pub(crate) fn new(key: &str) -> Res<Self> {
        if let Some(path) = key.strip_prefix("system/backups/") {
            return Self::parse_backup(path);
        }
        let path = key
            .strip_prefix("system/objects/")
            .ok_or(Error::Forbidden)?;
        let (object_id, digest) = path.split_once('/').ok_or(Error::Forbidden)?;
        if !uuid_segment(object_id) || !sha256_segment(digest) {
            return Err(Error::Forbidden);
        }
        let parents = vec![c"system".into(), c"objects".into(), cstr_part(object_id)?];
        Ok(Self {
            parents,
            name: cstr_part(digest)?,
            pending: cstr_part(&format!("{digest}.pending"))?,
        })
    }

    fn parse_backup(path: &str) -> Res<Self> {
        let (gen_id, rest) = path.split_once('/').ok_or(Error::Forbidden)?;
        let (kind, name) = rest.split_once('/').ok_or(Error::Forbidden)?;
        if !uuid_segment(gen_id)
            || !uuid_segment(name)
            || !matches!(kind, "database" | "managed" | "manifest")
        {
            return Err(Error::Forbidden);
        }
        let parents = vec![
            c"system".into(),
            c"backups".into(),
            cstr_part(gen_id)?,
            cstr_part(kind)?,
        ];
        Ok(Self {
            parents,
            name: cstr_part(name)?,
            pending: cstr_part(&format!("{name}.pending"))?,
        })
    }

    pub(crate) fn is_sealed_object(&self) -> bool {
        self.parents.len() == 3 && self.parents[1].as_c_str() == c"objects"
    }

    pub(crate) fn is_managed_backup(&self) -> bool {
        self.parents.len() == 4 && self.parents[3].as_c_str() == c"managed"
    }

    pub(crate) fn object_id(&self) -> Option<Uuid> {
        let raw = if self.is_sealed_object() {
            self.parents[2].as_bytes()
        } else {
            self.name.as_bytes()
        };
        Uuid::try_parse_ascii(raw).ok()
    }
}

fn cstr_part(part: &str) -> Res<CString> {
    CString::new(part).map_err(|_| Error::Forbidden)
}

fn uuid_segment(part: &str) -> bool {
    Uuid::parse_str(part).is_ok_and(|id| id.to_string() == part)
}

fn sha256_segment(part: &str) -> bool {
    part.len() == 64 && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
