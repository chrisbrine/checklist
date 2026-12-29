mod policy;
mod scope;

use super::{BrowserPeer, bind_session, verify_session};
use crate::challenges::{ChallengeSpec, consume};
use crate::owner::{CommandFuture, OwnerAttempt, VerifiedOwner, validate_args};
use crate::{AuthError, CredentialIdentity, CredentialsStore, now};
use checklist_domain::{
    browser_write::{BrowserAction, PROOF_PURPOSE, is_owner_challenge_method},
    identity::{Digest, Envelope, KeyPurpose, PublicKey, Signature, identifier_valid},
};
use checklist_store_admission::{
    AdmissionStore, Caller, Command, CommandDigest, CommandId, IssuerKind, Receipt, ReceiptBody,
    ReceiptOutcome, RemovalScope, Scope, Terminal,
};
use checklist_store_core::{Error, Lane};
use serde::Serialize;
use serde_json::Value;
use sqlx::PgConnection;
use time::Duration;
use uuid::Uuid;

pub struct BrowserOwnerIntent<'a> {
    pub method: &'a str,
    pub project: Option<&'a str>,
    pub command_id: CommandId,
    pub args: &'a Value,
}

pub struct BrowserOwnerSubmission<'a> {
    pub intent: BrowserOwnerIntent<'a>,
    pub admission: &'a str,
    pub challenge_id: Uuid,
    pub signature: Signature,
}

#[derive(Serialize)]
pub(crate) struct OwnerEnvelope<'a> {
    #[serde(flatten)]
    pub(crate) base: Envelope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) grant_generation: Option<String>,
    pub(crate) login: &'a str,
    pub(crate) web_origin: &'a str,
    pub(crate) session_binding_sha256: Digest,
}

#[derive(Serialize)]
pub struct BrowserOwnerChallenge<'a> {
    command_id: Uuid,
    command_admission: String,
    challenge_id: Uuid,
    envelope: OwnerEnvelope<'a>,
}

struct Authority {
    reader: CredentialIdentity,
    principal: String,
    grant_generation: Option<i64>,
}

impl Authority {
    fn caller(&self) -> Caller<'_> {
        Caller::Issuer {
            principal: &self.principal,
            id: &self.reader.id,
            kind: IssuerKind::BrowserReader,
            generation: self.reader.generation,
            authority_epoch: self.reader.epoch,
        }
    }

    fn envelope<'a>(&self, base: Envelope, peer: &BrowserPeer<'a>) -> OwnerEnvelope<'a> {
        owner_envelope(base, self.grant_generation, peer)
    }

    async fn spec<'a>(
        &'a self,
        db: &mut PgConnection,
        intent: &BrowserOwnerIntent<'a>,
        digest: CommandDigest,
    ) -> Result<ChallengeSpec<'a>, Error> {
        Ok(ChallengeSpec {
            epoch: self.reader.epoch,
            issuer_id: &self.reader.id,
            issuer_exists: true,
            generation: self.reader.generation,
            purpose: PROOF_PURPOSE,
            method: intent.method,
            project: intent.project,
            grant_generation: self.grant_generation,
            command_id: Some(intent.command_id.as_uuid()),
            digest: Digest::from_slice(digest.bytes())?,
            enrollment: None,
            expires: now(db).await? + Duration::seconds(60),
        })
    }
}

fn owner_envelope<'a>(
    base: Envelope,
    grant_generation: Option<i64>,
    peer: &BrowserPeer<'a>,
) -> OwnerEnvelope<'a> {
    OwnerEnvelope {
        base,
        grant_generation: grant_generation.map(|g| g.to_string()),
        login: peer.login,
        web_origin: peer.origin,
        session_binding_sha256: Digest::hash(peer.session.as_bytes()),
    }
}

impl BrowserOwnerIntent<'_> {
    fn digest(&self) -> Result<CommandDigest, Error> {
        validate_args(self.args)?;
        if !is_owner_challenge_method(self.method)
            || self.project.is_some_and(|p| !identifier_valid(p))
            || self.command_id.as_uuid().is_nil()
        {
            return Err(Error::InvalidInput);
        }
        CommandDigest::from_normalized(self.method, self.project, self.args)
    }
}

impl CredentialsStore {
    pub async fn browser_owner_challenge<'a>(
        &self,
        admission: &AdmissionStore,
        access: &str,
        peer: BrowserPeer<'a>,
        intent: BrowserOwnerIntent<'_>,
    ) -> Result<BrowserOwnerChallenge<'a>, AuthError> {
        let digest = intent.digest()?;
        let (mut tx, install) = self.primary.begin(Lane::Write).await?;
        let authority = self
            .browser_owner_authority(&mut tx, access, &peer, &intent, install.authority_epoch)
            .await?;
        scope::check_targets(&mut tx, &authority, &intent, digest).await?;
        let minted = admission.mint_browser_command(authority.caller(), intent.command_id)?;
        let spec = authority.spec(&mut tx, &intent, digest).await?;
        let challenge = self.new_challenge(&mut tx, spec).await?;
        let envelope = authority.envelope(challenge.envelope, &peer);
        let challenge_id = envelope.base.challenge_id;
        bind_session(&mut tx, challenge_id, peer_digest(&peer)?).await?;
        tx.commit().await?;
        Ok(BrowserOwnerChallenge {
            command_id: minted.command_id.as_uuid(),
            command_admission: minted.proof().to_owned(),
            challenge_id,
            envelope,
        })
    }

    pub(crate) async fn verify_browser_owner_attempt(
        &self,
        db: &mut PgConnection,
        subject: &CredentialIdentity,
        attempt: &OwnerAttempt<'_>,
        grant_generation: Option<i64>,
    ) -> Result<(Envelope, PublicKey, Value), Error> {
        let verified = checklist_store_core::current_browser_owner().ok_or(Error::Unauthorized)?;
        let peer = BrowserPeer::from_verified(&verified);
        let headers = attempt.signature.ok_or(Error::Unauthorized)?;
        if headers.device_id != subject.id {
            return Err(Error::Unauthorized);
        }
        let row = self
            .challenge_row(db, headers.challenge_id, subject.epoch, Some(&subject.id))
            .await?;
        let spec = ChallengeSpec {
            epoch: subject.epoch,
            issuer_id: &subject.id,
            issuer_exists: true,
            generation: subject.generation,
            purpose: PROOF_PURPOSE,
            method: attempt.method,
            project: attempt.project,
            grant_generation,
            command_id: Some(attempt.id.as_uuid()),
            digest: attempt.digest,
            enrollment: None,
            expires: now(db).await? + Duration::seconds(60),
        };
        let base = self.bound_envelope(&row, headers.challenge_id, &spec, attempt.id.as_uuid())?;
        verify_session(db, headers.challenge_id, peer_digest(&peer)?).await?;
        let envelope = owner_envelope(base, grant_generation, &peer);
        let key = crate::pairing::current_key(
            db,
            &subject.id,
            subject.generation,
            KeyPurpose::BrowserGatewaySigning,
        )
        .await?;
        key.verify_canonical(&envelope, &headers.signature)
            .map_err(|_| Error::Unauthorized)?;
        let stored = crate::json(&envelope)?;
        Ok((envelope.base, key, stored))
    }

    pub async fn submit_browser_owner<F>(
        &self,
        admission: &AdmissionStore,
        access: &str,
        peer: BrowserPeer<'_>,
        submission: BrowserOwnerSubmission<'_>,
        mut apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send,
    {
        let intent = &submission.intent;
        let digest = intent.digest()?;
        let (mut tx, install) = self.primary.begin(Lane::Read).await?;
        let authority = self
            .browser_owner_authority(&mut tx, access, &peer, intent, install.authority_epoch)
            .await?;
        tx.commit().await?;
        let scope = match (intent.project, authority.grant_generation) {
            (Some(id), Some(grant_generation)) => Scope::Project {
                id,
                grant_generation,
            },
            (None, None) => Scope::Installation,
            _ => return Err(Error::Unauthorized.into()),
        };
        let command = Command {
            caller: authority.caller(),
            scope,
            method: intent.method,
            wire_id: &intent.command_id.to_string(),
            proof: Some(submission.admission),
            digest,
            legacy_digest: None,
            removal_scope: if intent.project.is_some() {
                RemovalScope::Project
            } else {
                RemovalScope::Store
            },
            removes_content: false,
        };
        let owner = VerifiedOwner::browser(submission.challenge_id, authority.principal.clone());
        let policy = policy::Policy {
            service: self,
            admission,
            access,
            peer,
            submission,
            digest,
        };
        let mut receipt = admission
            .submit(&command, &policy, async move |db| {
                apply(db, owner.clone()).await
            })
            .await?;
        self.load_browser_payload(&mut receipt, &policy).await?;
        Ok(receipt)
    }

    async fn load_browser_payload(
        &self,
        receipt: &mut Receipt,
        policy: &policy::Policy<'_>,
    ) -> Result<(), AuthError> {
        let ReceiptOutcome::Terminal(Terminal::Success(body @ ReceiptBody::Payload(_))) =
            &mut receipt.outcome
        else {
            return Ok(());
        };
        let (_, id) = body.split();
        let (mut tx, install) = self.primary.begin(Lane::Read).await?;
        let intent = &policy.submission.intent;
        let authority = self
            .browser_owner_authority(
                &mut tx,
                policy.access,
                &policy.peer,
                intent,
                install.authority_epoch,
            )
            .await?;
        if !scope::existing_command(&mut tx, &authority, intent, policy.digest).await? {
            return Err(Error::IdempotencyConflict.into());
        }
        let data =
            checklist_store_admission::read_receipt_payload(&mut tx, id.ok_or(Error::Conflict)?)
                .await?;
        tx.commit().await?;
        *body = ReceiptBody::Inline(data);
        Ok(())
    }
}

fn peer_digest(peer: &BrowserPeer<'_>) -> Result<Digest, Error> {
    Ok(Digest::canonical(&(
        peer.login,
        peer.origin,
        Digest::hash(peer.session.as_bytes()),
    ))?)
}
