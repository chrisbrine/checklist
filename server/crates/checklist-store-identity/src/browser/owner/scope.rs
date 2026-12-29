use super::*;

impl CredentialsStore {
    pub(super) async fn browser_owner_authority(
        &self,
        db: &mut PgConnection,
        access: &str,
        peer: &BrowserPeer<'_>,
        intent: &BrowserOwnerIntent<'_>,
        epoch: i64,
    ) -> Result<Authority, AuthError> {
        let reader = self
            .check_browser_owner_session(db, access, peer, epoch)
            .await?;
        let legacy = BrowserAction::from_method(intent.method);
        let grant_generation = match (intent.project, legacy) {
            (Some(project), Some(_)) => Some(
                sqlx::query_scalar(
                    "SELECT 1::bigint FROM checklist.projects p
                     WHERE p.id=$1 AND NOT p.archived FOR SHARE OF p",
                )
                .bind(project)
                .fetch_optional(&mut *db)
                .await?
                .ok_or(Error::CapabilityForbidden)?,
            ),
            (None, Some(_)) => return Err(Error::InvalidInput.into()),
            (Some(project), None) => Some(
                sqlx::query_scalar(
                    "SELECT 1::bigint FROM checklist.projects p WHERE p.id=$1 FOR SHARE OF p",
                )
                .bind(project)
                .fetch_optional(&mut *db)
                .await?
                .ok_or(Error::NotFound)?,
            ),
            (None, None) => None,
        };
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

pub(super) async fn existing_command(
    db: &mut PgConnection,
    authority: &Authority,
    intent: &BrowserOwnerIntent<'_>,
    digest: CommandDigest,
) -> Result<bool, Error> {
    let existing: Option<(bool, bool)> = sqlx::query_as(
        "SELECT COALESCE(c.project_id IS NOT DISTINCT FROM $3 AND c.method=$4 AND c.digest=$5
                         AND c.incarnation=i.incarnation,false),
                EXISTS (SELECT FROM checklist.owner_proofs p
                    WHERE p.principal=c.principal AND p.command_id=$6 AND p.incarnation=c.incarnation
                      AND p.device_id=$7 AND p.proof_kind='browser_authelia_session'
                      AND p.project_id IS NOT DISTINCT FROM c.project_id AND p.action=c.method
                      AND p.payload_digest=c.digest
                      AND p.signed_envelope->>'grant_generation' IS NOT DISTINCT FROM $8::bigint::text)
         FROM checklist.commands c CROSS JOIN checklist.installation i
         WHERE c.principal=$1 AND c.command_id=$2",
    )
    .bind(&authority.principal)
    .bind(intent.command_id.to_string())
    .bind(intent.project)
    .bind(intent.method)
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
    match BrowserAction::from_method(intent.method) {
        Some(BrowserAction::MessageSend) => check_message(db, intent).await?,
        Some(_) => check_request(db, intent).await?,
        None => {}
    }
    Ok(false)
}

async fn check_message(
    db: &mut PgConnection,
    intent: &BrowserOwnerIntent<'_>,
) -> Result<(), Error> {
    let project = intent.project.ok_or(Error::InvalidInput)?;
    let ticket = intent.args["task_id"].as_str();
    let agent = intent.args["recipient"]["session_id"].as_str();
    let found: bool = sqlx::query_scalar(
        "SELECT ($2::text IS NULL OR EXISTS (SELECT FROM checklist.tickets
                       WHERE project_id=$1 AND (id=$2 OR key=$2) AND NOT archived AND NOT trashed AND NOT purged))
            AND ($3::text IS NULL OR EXISTS (
                   SELECT FROM checklist.session_projects sp JOIN checklist.sessions s ON s.id=sp.session_id
                   WHERE sp.project_id=$1 AND s.id=$3 AND sp.status='active'
                     AND sp.generation=s.authorization_generation AND s.ended_at IS NULL))",
    ).bind(project).bind(ticket).bind(agent).fetch_one(db).await?;
    found.then_some(()).ok_or(Error::NotFound)
}

async fn check_request(
    db: &mut PgConnection,
    intent: &BrowserOwnerIntent<'_>,
) -> Result<(), Error> {
    let project = intent.project.ok_or(Error::InvalidInput)?;
    let request = intent.args["request_id"]
        .as_str()
        .filter(|id| identifier_valid(id))
        .ok_or(Error::InvalidInput)?;
    let expected = intent.args["expected_revision"]
        .as_i64()
        .filter(|revision| *revision > 0)
        .ok_or(Error::InvalidInput)?;
    let (revision, form_revision, state, form): (i64, i64, String, Value) = sqlx::query_as(
        "SELECT revision::bigint,form_revision::bigint,state,form::jsonb
         FROM checklist.human_requests WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(request)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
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
