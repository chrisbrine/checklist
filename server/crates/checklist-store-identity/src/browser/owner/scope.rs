use super::*;
use checklist_domain::identity::BrowserCapability::{self, *};

impl CredentialsStore {
    pub(super) async fn browser_owner_authority(
        &self,
        db: &mut PgConnection,
        access: &str,
        peer: &BrowserPeer<'_>,
        intent: &BrowserOwnerIntent<'_>,
        epoch: i64,
    ) -> Result<Authority, AuthError> {
        let (reader, _) = self.check_browser_credential(db, access, epoch).await?;
        peer.check(db, &reader.id).await?;
        let (grant_generation, caps): (i64, Value) = sqlx::query_as(
            "SELECT g.generation::bigint,g.capabilities::jsonb
             FROM checklist.project_grants g JOIN checklist.projects p ON p.id=g.project_id
             WHERE g.issuer_id=$1 AND g.project_id=$2 AND g.revoked_at IS NULL
               AND g.workspace_id IS NULL AND NOT p.archived FOR SHARE OF g,p",
        )
        .bind(&reader.id)
        .bind(intent.project)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::CapabilityForbidden)?;
        let caps: Vec<BrowserCapability> =
            serde_json::from_value(caps).map_err(|_| Error::CapabilityForbidden)?;
        if !BrowserCapability::allows_write(&caps, intent.action) {
            return Err(Error::CapabilityForbidden.into());
        }
        if intent.action == BrowserAction::MessageSend {
            message_scope(intent.args, &caps)?;
        }
        let principal = sqlx::query_scalar(
            "SELECT principal::text FROM checklist.identity_owner_state WHERE initialized FOR SHARE",
        )
        .fetch_optional(db)
        .await?
        .ok_or(Error::Unauthorized)?;
        Ok(Authority {
            reader,
            principal,
            grant_generation,
        })
    }
}

fn message_scope(args: &Value, caps: &[BrowserCapability]) -> Result<(), Error> {
    let ticket = match args.get("task_id").filter(|value| !value.is_null()) {
        Some(value) if value.as_str().is_some_and(identifier_valid) => true,
        Some(_) => return Err(Error::InvalidInput),
        None => false,
    };
    let explicit = args.get("recipient").is_some();
    if !ticket && !explicit {
        return Err(Error::InvalidInput);
    }
    if (ticket && !caps.contains(&TicketDetailRead)) || (explicit && !caps.contains(&AgentsRead)) {
        return Err(Error::CapabilityForbidden);
    }
    if [
        "triage_id",
        "epic_id",
        "correction_of",
        "mention_target",
        "owner_request_ref",
    ]
    .iter()
    .any(|field| args.get(*field).is_some_and(|value| !value.is_null()))
        || args
            .get("requires_action")
            .is_some_and(|value| value != false)
    {
        return Err(Error::CapabilityForbidden);
    }
    Ok(())
}

pub(super) async fn existing_command(
    db: &mut PgConnection,
    authority: &Authority,
    intent: &BrowserOwnerIntent<'_>,
    digest: CommandDigest,
) -> Result<bool, Error> {
    let existing: Option<(bool, bool)> = sqlx::query_as(
        "SELECT COALESCE(c.project_id=$3 AND c.method=$4 AND c.digest=$5
                         AND c.incarnation=i.incarnation,false),
                EXISTS (SELECT FROM checklist.owner_proofs p
                    WHERE p.principal=c.principal AND p.command_id=$6 AND p.incarnation=c.incarnation
                      AND p.device_id=$7 AND p.proof_kind='browser_authelia_session'
                      AND p.project_id=c.project_id AND p.action=c.method AND p.payload_digest=c.digest
                      AND p.signed_envelope->>'grant_generation'=$8::bigint::text)
         FROM checklist.commands c CROSS JOIN checklist.installation i
         WHERE c.principal=$1 AND c.command_id=$2",
    )
    .bind(&authority.principal)
    .bind(intent.command_id.to_string())
    .bind(intent.project)
    .bind(intent.action.method())
    .bind(digest.bytes())
    .bind(intent.command_id.as_uuid())
    .bind(&authority.reader.id)
    .bind(authority.grant_generation)
    .fetch_optional(db)
    .await?;
    match existing {
        Some((true, true)) => Ok(true),
        Some(_) => Err(Error::IdempotencyConflict),
        None => Ok(false),
    }
}

/// Check the intent and report whether it replays a matching receipt.
pub(super) async fn check_targets(
    db: &mut PgConnection,
    authority: &Authority,
    intent: &BrowserOwnerIntent<'_>,
    digest: CommandDigest,
) -> Result<bool, Error> {
    if existing_command(db, authority, intent, digest).await? {
        return Ok(true);
    }
    match intent.action {
        BrowserAction::MessageSend => check_message(db, intent).await?,
        _ => check_request(db, intent).await?,
    }
    Ok(false)
}

async fn check_message(
    db: &mut PgConnection,
    intent: &BrowserOwnerIntent<'_>,
) -> Result<(), Error> {
    let ticket = intent.args["task_id"].as_str();
    let agent = intent.args["recipient"]["session_id"].as_str();
    let found: bool = sqlx::query_scalar(
        "SELECT ($2::text IS NULL OR EXISTS (SELECT FROM checklist.tickets
                       WHERE project_id=$1 AND (id=$2 OR key=$2) AND NOT archived AND NOT trashed AND NOT purged))
            AND ($3::text IS NULL OR EXISTS (
                   SELECT FROM checklist.session_projects sp JOIN checklist.sessions s ON s.id=sp.session_id
                   WHERE sp.project_id=$1 AND s.id=$3 AND sp.status='active'
                     AND sp.generation=s.authorization_generation AND s.ended_at IS NULL))",
    ).bind(intent.project).bind(ticket).bind(agent).fetch_one(db).await?;
    found.then_some(()).ok_or(Error::NotFound)
}

async fn check_request(
    db: &mut PgConnection,
    intent: &BrowserOwnerIntent<'_>,
) -> Result<(), Error> {
    let request = intent.args["request_id"]
        .as_str()
        .filter(|id| identifier_valid(id))
        .ok_or(Error::InvalidInput)?;
    let expected = intent.args["expected_revision"]
        .as_i64()
        .filter(|revision| *revision > 0)
        .ok_or(Error::InvalidInput)?;
    let (revision, form_revision, state, form, protected): (i64, i64, String, Value, bool) = sqlx::query_as(
        "SELECT revision::bigint,form_revision::bigint,state,form::jsonb,
                (target_attachment_id IS NOT NULL OR target_manifest_id IS NOT NULL OR details ? 'review_request_id'
                 OR form->>'target_attachment_id' IS NOT NULL OR form->>'target_manifest_id' IS NOT NULL
                 OR form->>'review_request_id' IS NOT NULL)
         FROM checklist.human_requests WHERE project_id=$1 AND id=$2",
    ).bind(intent.project).bind(request).fetch_optional(db).await?.ok_or(Error::NotFound)?;
    if protected
        || intent
            .args
            .get("files")
            .is_some_and(|files| !files.as_array().is_some_and(Vec::is_empty))
    {
        return Err(Error::CapabilityForbidden);
    }
    if revision != expected
        || state != "pending"
        || !form_matches(intent.args, &form, form_revision)?
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn form_matches(args: &Value, form: &Value, revision: i64) -> Result<bool, Error> {
    let identity = crate::json(&Digest::canonical(form)?)?;
    Ok(args
        .get("form_revision")
        .is_none_or(|value| value.as_i64() == Some(revision))
        && args
            .get("form_identity")
            .is_none_or(|value| value == &identity))
}
