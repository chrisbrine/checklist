use std::sync::Arc;

use checklist_store_core::{Error, Identity, Installation, Lane, Primary};
use sqlx::{Postgres, Transaction};

use crate::{Admission, Caller, Command, CommandId, IssuerKind, proof::AdmissionKey};

/// Command and lease execution on a single verified primary.
pub struct AdmissionStore {
    pub(crate) primary: Arc<Primary>,
    pub(crate) identity: Identity,
    pub(crate) admission_key: Arc<AdmissionKey>,
}

impl AdmissionStore {
    pub fn new(primary: Arc<Primary>, admission_key: Arc<AdmissionKey>) -> Self {
        Self {
            identity: primary.identity(),
            primary,
            admission_key,
        }
    }

    pub fn identity(&self) -> Identity {
        self.identity
    }

    pub fn mint_browser_command(
        &self,
        caller: Caller<'_>,
        id: CommandId,
    ) -> Result<Admission, Error> {
        let basis = browser_basis(caller).ok_or(Error::Unauthorized)?;
        Ok(self.admission_key.mint_exact(self.identity, &basis, id))
    }

    pub fn verify_browser_command(
        &self,
        caller: Caller<'_>,
        id: CommandId,
        proof: &str,
    ) -> Result<(), Error> {
        let basis = browser_basis(caller).ok_or(Error::Unauthorized)?;
        self.admission_key
            .verify(self.identity, &basis, id, Some(proof))
            .map_err(|_| Error::OwnerProofRefused)
    }

    pub fn verify_principal_admission(
        &self,
        principal: &str,
        id: CommandId,
        proof: Option<&str>,
    ) -> Result<(), Error> {
        self.admission_key.verify(self.identity, principal, id, proof)
    }

    pub(crate) fn verify_command(
        &self,
        command: &Command<'_>,
        id: CommandId,
        proof: Option<&str>,
    ) -> Result<(), Error> {
        if let Some(basis) = browser_basis(command.caller) {
            return self
                .admission_key
                .verify(self.identity, &basis, id, proof)
                .map_err(|_| Error::OwnerProofRefused);
        }
        self.admission_key
            .verify(self.identity, command.caller.principal(), id, proof)
    }

    pub async fn begin(
        &self,
        lane: Lane,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        self.primary.begin(lane).await
    }
}

fn browser_basis(caller: Caller<'_>) -> Option<String> {
    let Caller::Issuer {
        principal,
        id,
        kind: IssuerKind::BrowserReader,
        generation,
        ..
    } = caller
    else {
        return None;
    };
    Some(format!("\0browser:{id}:{generation}:{principal}"))
}
