//! Authentication for publication of a machine's verified source object.

pub use checklist_store_native::source_capture::{
    ArchiveHold, CaptureTarget, FORMAT, METHOD, VerifiedArchive, hold_record, load_record,
    validate_submission,
};

use crate::{AgentAction, IdentityService, Mutation};
use checklist_domain::identity::{Audience, Origin, Permission};
use checklist_store_admission::{CommandOutcome, TransactionWork};
use checklist_store_core::Error;
use checklist_store_native::source_capture::PreparedRegistration;
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;

pub const ACTION: AgentAction = AgentAction {
    method: METHOD,
    capability: "work_submit",
    role: "worker",
    permission: Permission::Write,
};

pub struct Registration(checklist_store_native::source_capture::Registration);

impl Registration {
    pub async fn new(
        identity: &IdentityService,
        origin: &Origin,
        access: &str,
        project: &str,
        args: &Value,
        mutation: &Mutation<'_>,
    ) -> Result<Self, ReadError> {
        if mutation.signature.is_some() {
            return Err(Error::Unauthorized.into());
        }
        let prepared =
            PreparedRegistration::parse(origin, args, mutation.command_id, mutation.admission)?;
        let subject = identity.authenticate(access, Audience::Agent).await?;
        Ok(Self(prepared.bind(
            project,
            subject.issuer_id(),
            subject.generation(),
        )))
    }

    pub async fn apply(
        &self,
        db: &mut PgConnection,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        self.0.apply(db).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_domain::identity::Digest;
    use serde_json::json;

    #[test]
    fn source_reference_requires_the_registered_digest() {
        let record =
            json!({"format":FORMAT, "capture_id":"capture", "sha256":Digest::hash(b"source")});
        let mut reference = json!({"capture_id":"capture"});
        assert!(matches!(
            validate_submission(&reference, &record),
            Err(ReadError::Rule("INVALID_INPUT", _))
        ));
        reference["sha256"] = json!(Digest::hash(b"different source"));
        assert!(matches!(
            validate_submission(&reference, &record),
            Err(ReadError::Rule("EVIDENCE_STALE", _))
        ));
        reference["sha256"] = record["sha256"].clone();
        validate_submission(&reference, &record).unwrap();
        validate_submission(&json!({"capture_id":"old-capture"}), &json!({})).unwrap();
    }
}
