//! Work authority and reservation predicates, independent of physical I/O.
use crate::identity::identifier_valid;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod file_request;
pub use file_request::{
    BatchClaimScope, FILE_SCOPE_LIMIT, FileScopeLookup, PATH_BYTE_LIMIT, RequestedFile,
    TransferClaimScope,
};
mod file_proof;
pub use file_proof::{
    FILE_SCOPE_PROOF_META, FILE_SCOPE_PURPOSE, FLEET_WORKSPACE_STORAGE_PREFIX, FileScopeBinding,
    FileScopeReport, SignedFileScopes, filesystem_storage_id, fleet_workspace_storage,
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Read,
    Write,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FileScope {
    pub storage_id: String,
    #[serde(rename = "canonical_key", alias = "canonical_path")]
    pub canonical_path: String,
    pub declared_path: String,
    pub access: Access,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Lane {
    pub lane_id: String,
    #[serde(default = "one")]
    pub units: i32,
}

fn one() -> i32 {
    1
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Scopes {
    pub files: Vec<FileScope>,
    pub lanes: Vec<Lane>,
}

/// Internal result of host attestation, never deserialized from command JSON.
/// Coordinates refer to the common physical namespace, not a machine's mount path.
pub struct VerifiedFiles {
    pub workspace: String,
    pub workspace_revision: i64,
    pub root_fingerprint: [u8; 32],
    pub session: String,
    pub generation: i64,
    files: Vec<FileScope>,
    expires_at: Option<i64>,
}

pub struct VerifiedHostFiles<'a> {
    pub workspace: String,
    pub workspace_revision: i64,
    pub root_fingerprint: [u8; 32],
    pub session: String,
    pub generation: i64,
    pub storage: &'a str,
    pub root: &'a str,
    pub files: Vec<FileScope>,
}

impl VerifiedFiles {
    /// The broker must have verified alias identity, path resolution and the final
    /// declared link for the whole request. No canonicalization occurs on the server.
    pub fn from_verified_host(input: VerifiedHostFiles<'_>) -> Result<Self, &'static str> {
        let VerifiedHostFiles {
            workspace,
            workspace_revision,
            root_fingerprint,
            session,
            generation,
            storage,
            root,
            files,
        } = input;
        if !identifier_valid(storage)
            || !identifier_valid(&workspace)
            || !identifier_valid(&session)
            || workspace_revision < crate::revision::INITIAL.cast_signed()
            || generation < 1
            || !absolute(root)
        {
            return Err("FILE_ACCESS_REQUIRED");
        }
        validate_files(&files)?;
        if files.iter().any(|scope| {
            scope.storage_id != storage
                || !contains(root, &scope.canonical_path)
                || !contains(root, &scope.declared_path)
        }) {
            return Err("ROOT_MISMATCH");
        }
        Ok(Self {
            workspace,
            workspace_revision,
            root_fingerprint,
            session,
            generation,
            files,
            expires_at: None,
        })
    }

    pub fn with_expiry(mut self, unix_seconds: i64) -> Self {
        self.expires_at = Some(unix_seconds);
        self
    }

    pub fn expires_at(&self) -> Option<i64> {
        self.expires_at
    }

    pub fn files(&self) -> &[FileScope] {
        &self.files
    }
}

pub fn absolute(path: &str) -> bool {
    path == "/"
        || (path.starts_with('/')
            && !path.contains('\0')
            && path[1..]
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..")))
}

pub fn contains(parent: &str, path: &str) -> bool {
    parent == path
        || (parent == "/" && path.starts_with('/'))
        || path
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub fn overlaps(first: &str, second: &str) -> bool {
    contains(first, second) || contains(second, first)
}

// Limit derived index rows while preserving the complete canonical string.
// A 4,096-byte ordinary input can contain at most 2,049 slash components.
const MAX_PATH_PREFIXES: usize = 4096;

fn validate_files(files: &[FileScope]) -> Result<(), &'static str> {
    let mut paths = BTreeSet::new();
    if files.len() > FILE_SCOPE_LIMIT
        || files.iter().any(|scope| {
            !identifier_valid(&scope.storage_id)
                || !absolute(&scope.canonical_path)
                || scope
                    .canonical_path
                    .bytes()
                    .filter(|byte| *byte == b'/')
                    .count()
                    >= MAX_PATH_PREFIXES
                || !absolute(&scope.declared_path)
                || !paths.insert((&scope.storage_id, &scope.canonical_path))
        })
    {
        return Err("INVALID_INPUT");
    }
    Ok(())
}

impl Scopes {
    pub fn validate(&self) -> Result<(), &'static str> {
        validate_files(&self.files)?;
        let mut names = BTreeSet::new();
        if self.lanes.len() > 32
            || self.lanes.iter().any(|lane| {
                lane.lane_id.is_empty()
                    || lane.lane_id.len() > 100
                    || !lane
                        .lane_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                    || !(1..=32).contains(&lane.units)
                    || !names.insert(&lane.lane_id)
            })
        {
            return Err("INVALID_INPUT");
        }
        Ok(())
    }

    pub fn writable(&self) -> bool {
        !self.lanes.is_empty() || self.files.iter().any(|file| file.access == Access::Write)
    }

    pub fn encloses_file(&self, file: &FileScope) -> bool {
        self.files.iter().any(|parent| {
            parent.storage_id == file.storage_id
                && (parent.access == Access::Write || file.access == Access::Read)
                && contains(&parent.canonical_path, &file.canonical_path)
        })
    }

    pub fn units(&self, lane: &str) -> i32 {
        self.lanes
            .iter()
            .find(|scope| scope.lane_id == lane)
            .map_or(0, |scope| scope.units)
    }

    pub fn encloses(&self, child: &Self) -> bool {
        child.files.iter().all(|file| self.encloses_file(file))
            && child
                .lanes
                .iter()
                .all(|lane| self.units(&lane.lane_id) >= lane.units)
    }
}
