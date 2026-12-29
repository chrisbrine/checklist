//! The facts that recognise a folder over a recreated container and a restart (CL-1027).

use checklist_domain::identity::{Digest, InvalidIdentity, identifier_valid};
use serde::{Deserialize, Serialize};

const NANOS_PER_SECOND: u32 = 1_000_000_000;

/// The agent service that serves a folder and, where the file system gives them, the marks
/// of the folder itself. The root host reads all of it; no container user can set it.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LastingFolder {
    /// The container name in the host's root-only configuration.
    pub service: String,
    pub marks: Option<FolderMarks>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FolderMarks {
    /// A digest of the host's machine ID, never the ID itself.
    pub host: Digest,
    /// The file system's own ID, never its device number.
    pub filesystem: String,
    /// The kernel's file handle, `<type>:<bytes>` in hex. It holds the inode and its
    /// generation, so a new folder with a reused inode has another handle.
    pub handle: String,
    /// The folder's birth time: seconds and nanoseconds since 1970.
    pub born: (i64, u32),
}

impl LastingFolder {
    pub(super) fn folder_key(&self) -> Result<Option<String>, InvalidIdentity> {
        if !identifier_valid(&self.service) {
            return Err(InvalidIdentity);
        }
        let Some(marks) = &self.marks else {
            return Ok(None);
        };
        marks.validate()?;
        let digest = Digest::canonical(&(
            "checklist-container-folder-v2",
            marks.host,
            &self.service,
            &marks.filesystem,
            &marks.handle,
            // Decimal strings keep the full precision in canonical JSON.
            marks.born.0.to_string(),
            marks.born.1.to_string(),
        ))?;
        Ok(Some(format!("folder-key:{digest}")))
    }
}

impl FolderMarks {
    fn validate(&self) -> Result<(), InvalidIdentity> {
        let handle = self.handle.split_once(':').is_some_and(|(kind, bytes)| {
            (1..=8).contains(&kind.len())
                && Digest::valid_hex(kind, kind.len())
                && (2..=256).contains(&bytes.len())
                && bytes.len().is_multiple_of(2)
                && Digest::valid_hex(bytes, bytes.len())
        });
        let born = self.born.0 > 0 && self.born.1 < NANOS_PER_SECOND;
        (identifier_valid(&self.filesystem) && handle && born)
            .then_some(())
            .ok_or(InvalidIdentity)
    }

    /// The birth time in microseconds since 1970, rounded down.
    pub fn born_micros(&self) -> Option<i64> {
        let micros = self.born.0.checked_mul(1_000_000)?;
        micros.checked_add(i64::from(self.born.1 / 1_000))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> LastingFolder {
        LastingFolder {
            service: "t3code".into(),
            marks: Some(FolderMarks {
                host: Digest::hash(b"host"),
                filesystem: "fleet-fs-1".into(),
                handle: "81:936486200200000029fee4fa".into(),
                born: (1_797_883_944, 676_667_216),
            }),
        }
    }

    #[test]
    fn every_fact_changes_the_key() {
        let key = folder().folder_key().unwrap();
        assert!(
            key.as_ref()
                .is_some_and(|key| key.starts_with("folder-key:"))
        );
        let changes: [fn(&mut LastingFolder); 6] = [
            |f| f.marks.as_mut().unwrap().host = Digest::hash(b"other host"),
            |f| f.service = "agent-claude-1".into(),
            |f| f.marks.as_mut().unwrap().filesystem = "fleet-fs-2".into(),
            |f| f.marks.as_mut().unwrap().handle = "81:93648620020000002afee4fa".into(),
            |f| f.marks.as_mut().unwrap().born.0 += 1,
            |f| f.marks.as_mut().unwrap().born.1 += 1,
        ];
        for change in changes {
            let mut other = folder();
            change(&mut other);
            assert_ne!(other.folder_key().unwrap(), key);
        }
    }

    #[test]
    fn a_folder_without_marks_has_no_key_and_unclear_marks_are_refused() {
        let mut plain = folder();
        plain.marks = None;
        assert_eq!(plain.folder_key(), Ok(None));
        let changes: [fn(&mut FolderMarks); 8] = [
            |m| m.filesystem = String::new(),
            |m| m.handle = String::new(),
            |m| m.handle = "81".into(),
            |m| m.handle = "81:".into(),
            |m| m.handle = "81:ABCD".into(),
            |m| m.handle = "81:abc".into(),
            |m| m.born.0 = 0,
            |m| m.born.1 = NANOS_PER_SECOND,
        ];
        for change in changes {
            let mut unclear = folder();
            change(unclear.marks.as_mut().unwrap());
            assert_eq!(unclear.folder_key(), Err(InvalidIdentity));
        }
    }

    #[test]
    fn birth_time_keeps_microseconds() {
        let marks = folder().marks.unwrap();
        assert_eq!(marks.born_micros(), Some(1_797_883_944_676_667));
    }
}
