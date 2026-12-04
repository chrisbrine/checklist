use std::{io, path::PathBuf};
use uuid::Uuid;

pub struct ObservedRoot {
    pub conversation: Uuid,
    pub workspace: PathBuf,
}

pub fn canonical_id(value: &str) -> io::Result<Uuid> {
    let id = Uuid::parse_str(value).map_err(|_| proof_refused())?;
    if id.is_nil() || id.hyphenated().to_string() != value {
        return Err(proof_refused());
    }
    Ok(id)
}

pub fn proof_refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "unverified provider binding",
    )
}
