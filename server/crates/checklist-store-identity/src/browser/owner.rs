mod policy;
mod scope;

use super::{BrowserPeer, bind_session, verify_session};
use crate::challenges::{ChallengeSpec, consume};
use crate::owner::{CommandFuture, VerifiedOwner, validate_args};
use crate::{AuthError, CredentialIdentity, CredentialsStore, now};
use checklist_domain::{
    browser_write::{BrowserAction, PROOF_PURPOSE},
    identity::{Digest, Envelope, KeyPurpose, Signature, identifier_valid},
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
    pub action: BrowserAction,
    pub project: &'a str,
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
struct OwnerEnvelope<'a> {
    #[serde(flatten)]
    base: Envelope,
    grant_generation: String,
    login: &'a str,
    web_origin: &'a str,
    session_binding_sha256: Digest,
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
    grant_generation: i64,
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
        OwnerEnvelope {
            base,
            grant_generation: self.grant_generation.to_string(),
            login: peer.login,
            web_origin: peer.origin,
            session_binding_sha256: Digest::hash(peer.session.as_bytes()),
        }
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
            method: intent.action.method(),
            project: Some(intent.project),
            grant_generation: Some(self.grant_generation),
            command_id: Some(intent.command_id.as_uuid()),
            digest: Digest::from_slice(digest.bytes())?,
            enrollment: None,
            expires: now(db).await? + Duration::seconds(60),
        })
    }
}

impl BrowserOwnerIntent<'_> {
    fn digest(&self) -> Result<CommandDigest, Error> {
        validate_args(self.args)?;
        if !identifier_valid(self.project) || self.command_id.as_uuid().is_nil() {
            return Err(Error::InvalidInput);
        }
        CommandDigest::from_normalized(self.action.method(), Some(self.project), self.args)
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
        let scope = Scope::Project {
            id: intent.project,
            grant_generation: authority.grant_generation,
        };
        let command = Command {
            caller: authority.caller(),
            scope,
            method: intent.action.method(),
            wire_id: &intent.command_id.to_string(),
            proof: Some(submission.admission),
            digest,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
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
