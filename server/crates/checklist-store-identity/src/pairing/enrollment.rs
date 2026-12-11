use super::{ApprovalBinding, ApprovalOwner, live_issuer};
use crate::challenges::{ChallengeSpec, MACHINE_PAIR, OWNER_PAIR};
use checklist_domain::identity::{Audience, Digest};
use checklist_store_core::Error;
use sqlx::PgConnection;
use time::OffsetDateTime;

pub(super) async fn check_approving_owner(
    db: &mut PgConnection,
    owner: Option<&ApprovalOwner>,
) -> Result<(), Error> {
    if let Some(owner) = owner {
        let issuer = live_issuer(db, &owner.issuer_id, false).await?;
        if issuer.kind != Audience::Owner.issuer_kind() || issuer.generation != owner.generation {
            return Err(Error::Unauthorized);
        }
    }
    Ok(())
}

pub(super) fn pair_spec(
    binding: &ApprovalBinding,
    expires: OffsetDateTime,
) -> Result<ChallengeSpec<'_>, Error> {
    let (purpose, method) = match binding.audience {
        Audience::Machine => (MACHINE_PAIR, "POST /v1/auth/machines/pair"),
        Audience::Owner => (OWNER_PAIR, "POST /v1/auth/owner/pair/finish"),
        Audience::Agent | Audience::Browser => return Err(Error::Unauthorized),
    };
    Ok(ChallengeSpec {
        epoch: binding.authority_epoch,
        issuer_id: &binding.target.issuer_id,
        issuer_exists: binding.purpose.successor(),
        generation: binding.target_generation,
        purpose,
        method,
        project: None,
        grant_generation: None,
        command_id: None,
        digest: Digest::canonical(binding)?,
        enrollment: Some((binding.approval_id, binding.purpose.as_str())),
        expires,
    })
}
