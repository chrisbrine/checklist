use super::*;
use checklist_domain::identity::{ProofKind, PublicKey};
use checklist_store_admission::{Access, Authorize};

pub(super) struct Policy<'a> {
    pub service: &'a CredentialsStore,
    pub admission: &'a AdmissionStore,
    pub access: &'a str,
    pub peer: BrowserPeer<'a>,
    pub submission: BrowserOwnerSubmission<'a>,
    pub digest: CommandDigest,
}

impl Authorize for Policy<'_> {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let authority = self.authority(db, caller, scope, access).await?;
        self.admission.verify_browser_command(
            caller,
            self.submission.intent.command_id,
            self.submission.admission,
        )?;
        self.admit_proof(db, &authority).await
    }
}

impl Policy<'_> {
    async fn authority(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<Authority, Error> {
        let intent = &self.submission.intent;
        let Caller::Issuer {
            kind: IssuerKind::BrowserReader,
            id,
            principal,
            generation,
            authority_epoch,
        } = caller
        else {
            return Err(Error::Unauthorized);
        };
        if access
            != (Access::Command {
                method: intent.method,
            })
            || scope.project() != intent.project
        {
            return Err(Error::Unauthorized);
        }
        let authority = self
            .service
            .browser_owner_authority(db, self.access, &self.peer, intent, authority_epoch)
            .await?;
        if (
            authority.reader.id.as_str(),
            authority.principal.as_str(),
            authority.reader.generation,
            authority.grant_generation,
        ) != (id, principal, generation, scope.grant_generation())
        {
            return Err(Error::Unauthorized);
        }
        Ok(authority)
    }

    async fn admit_proof(&self, db: &mut PgConnection, authority: &Authority) -> Result<(), Error> {
        let intent = &self.submission.intent;
        let (envelope, key) = self.verify(db, authority).await.map_err(refused)?;
        crate::owner::lock_owner_intent(db, &authority.principal, intent.command_id).await?;
        let replay = scope::check_targets(db, authority, intent, self.digest).await?;
        consume(db, self.submission.challenge_id)
            .await
            .map_err(refused)?;
        if !replay {
            self.record_proof(db, authority, &envelope, &key).await?;
        }
        Ok(())
    }

    async fn verify(
        &self,
        db: &mut PgConnection,
        authority: &Authority,
    ) -> Result<(OwnerEnvelope<'_>, PublicKey), Error> {
        let intent = &self.submission.intent;
        let id = self.submission.challenge_id;
        let reader = &authority.reader;
        let row = self
            .service
            .challenge_row(db, id, reader.epoch, Some(&reader.id))
            .await?;
        let spec = authority.spec(db, intent, self.digest).await?;
        let base = self
            .service
            .bound_envelope(&row, id, &spec, intent.command_id.as_uuid())?;
        verify_session(db, id, peer_digest(&self.peer)?).await?;
        let envelope = authority.envelope(base, &self.peer);
        let key = crate::pairing::current_key(
            db,
            &reader.id,
            reader.generation,
            KeyPurpose::BrowserGatewaySigning,
        )
        .await?;
        key.verify_canonical(&envelope, &self.submission.signature)
            .map_err(|_| Error::Unauthorized)?;
        Ok((envelope, key))
    }

    async fn record_proof(
        &self,
        db: &mut PgConnection,
        authority: &Authority,
        envelope: &OwnerEnvelope<'_>,
        key: &PublicKey,
    ) -> Result<(), Error> {
        let base = &envelope.base;
        let fingerprint = key.fingerprint();
        crate::owner::insert_owner_proof_row(
            db,
            crate::owner::OwnerProofRow {
                challenge_id: base.challenge_id,
                device_id: &authority.reader.id,
                device_generation: authority.reader.generation,
                principal: &authority.principal,
                command_id: base.command_id,
                action: &base.method,
                project_id: base.project_id.as_deref(),
                incarnation: base.incarnation,
                payload_digest: self.digest.bytes(),
                key_fingerprint: fingerprint.as_bytes(),
                signature: self.submission.signature.as_bytes(),
                signed_envelope: crate::json(envelope)?,
                proof_kind: ProofKind::BrowserAutheliaSession.as_str(),
            },
        )
        .await
    }
}

fn refused(error: Error) -> Error {
    match error {
        Error::Unauthorized => Error::OwnerProofRefused,
        error => error,
    }
}
