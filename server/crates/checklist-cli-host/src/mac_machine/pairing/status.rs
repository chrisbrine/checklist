use super::super::rotation::rotation_fenced;
use super::{Attempt, Saved, io, reconcile};

pub(super) fn pairing_status(
    credentials: io::Result<Saved>,
    pending: io::Result<Attempt>,
    origin: &str,
) -> io::Result<bool> {
    match credentials {
        Ok(saved) if saved.origin == origin => {
            return saved.credentials.map(|_| true).ok_or_else(rotation_fenced);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(reconcile()),
    }
    match pending {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Ok(Attempt::Refused { .. }) => Ok(false),
        _ => Err(reconcile()),
    }
}
