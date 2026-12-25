use crate::identity_fixture::{OWNER_ID, OWNER_PRINCIPAL, PROJECT};
use checklist_store_admission::{Caller, IssuerKind, Scope};

pub(crate) const OWNER_CALLER: Caller<'static> = Caller::Issuer {
    principal: OWNER_PRINCIPAL,
    id: OWNER_ID,
    kind: IssuerKind::OwnerDevice,
    generation: 1,
    authority_epoch: 1,
};

pub(crate) const PROJECT_SCOPE: Scope<'static> = Scope::Project {
    id: PROJECT,
    grant_generation: 1,
};
