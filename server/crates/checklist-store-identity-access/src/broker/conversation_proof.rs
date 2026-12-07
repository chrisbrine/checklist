use super::*;
use checklist_domain::identity::ConversationProofTarget;

pub(super) async fn lock_reported_uuid(
    db: &mut PgConnection,
    proof: Option<&ConversationProofTarget>,
) -> Result<(), Error> {
    if let Some(uuid) = proof.and_then(|proof| proof.reported_uuid) {
        // Full UUID equality is enforced by the index. The advisory key also
        // serializes refused attempts so the flag survives the refused enrollment.
        let lock = i64::from_be_bytes(uuid.as_bytes()[..8].try_into().expect("UUID prefix"))
            ^ 0x434c_5052_4f4f_4655;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(lock)
            .execute(db)
            .await?;
    }
    Ok(())
}

pub(super) async fn admit_report(
    db: &mut PgConnection,
    proof: Option<&ConversationProofTarget>,
    (machine, project, binding): (&str, &str, &BrokerBinding),
    discovered: Option<&str>,
) -> Result<Option<EventDraft>, Error> {
    let prior = match (binding.binding_scope.as_str(), discovered) {
        ("claude_desktop" | "codex_desktop", Some(session)) => {
            checked_prior_report(db, session, proof).await?
        }
        _ => None,
    };
    if let Some(proof) = proof {
        let collision = check_collision(db, proof, (machine, project), discovered).await?;
        if collision.is_some() {
            return Ok(collision);
        }
    }
    if prior.is_some() && prior != proof.and_then(|proof| proof.reported_uuid) {
        return Err(Error::Unauthorized);
    }
    Ok(None)
}

async fn checked_prior_report(
    db: &mut PgConnection,
    session: &str,
    proof: Option<&ConversationProofTarget>,
) -> Result<Option<Uuid>, Error> {
    let (prior, proven, app_level): (Option<Uuid>, bool, bool) = sqlx::query_as(
        "SELECT reported_conversation_uuid, conversation_proof_location IS NOT NULL,
                COALESCE(conversation_proof_location->>'proof_level'='app_level', false)
         FROM checklist.sessions WHERE id=$1",
    )
    .bind(session)
    .fetch_one(db)
    .await?;
    if proven && proof.is_none()
        || app_level && proof.is_none_or(|proof| proof.signed_location.is_none())
    {
        return Err(Error::Unauthorized);
    }
    Ok(prior)
}

async fn check_collision(
    db: &mut PgConnection,
    proof: &ConversationProofTarget,
    (machine, project): (&str, &str),
    discovered: Option<&str>,
) -> Result<Option<EventDraft>, Error> {
    let Some(uuid) = proof.reported_uuid else {
        return Ok(None);
    };
    // Lock both session rows in one order. Two workers can simultaneously
    // report each other's UUID under different UUID advisory locks.
    let candidates: Vec<(String, bool)> = sqlx::query_as(
        "SELECT id::text, COALESCE(reported_conversation_uuid=$1 AND provider='claude'
                   AND ended_at IS NULL,false)
         FROM checklist.sessions
         WHERE (reported_conversation_uuid=$1 AND provider='claude' AND ended_at IS NULL)
            OR id=$2
         ORDER BY id FOR UPDATE",
    )
    .bind(uuid)
    .bind(discovered)
    .fetch_all(&mut *db)
    .await?;
    let Some((incumbent, _)) = candidates
        .into_iter()
        .find(|(id, claimant)| *claimant && Some(id.as_str()) != discovered)
    else {
        return Ok(None);
    };

    let refused = json!({
        "reported_uuid":uuid, "refused_machine":machine,
        "refused_worker_generation":proof.worker_generation,
        "delivery_attempt":proof.delivery_attempt,
    });
    flag_collision(db, &incumbent, &refused).await?;
    if let Some(other) = discovered {
        flag_collision(
            db,
            other,
            &json!({
                "reported_uuid":uuid, "incumbent_session":incumbent,
                "delivery_attempt":proof.delivery_attempt,
            }),
        )
        .await?;
    }
    Ok(Some(collision_event(
        (machine, project),
        incumbent,
        discovered,
        refused,
    )))
}

fn collision_event(
    (machine, project): (&str, &str),
    incumbent: String,
    discovered: Option<&str>,
    mut payload: Value,
) -> EventDraft {
    payload["incumbent_session"] = json!(incumbent);
    payload["refused_session"] = json!(discovered);
    EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.into()),
        entity_id: Some(project.into()),
        actor: machine.into(),
        kind: "conversation_proof_uuid_collision".into(),
        entity_kind: Some("project".into()),
        entity_revision: None,
        visibility: "owner".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload,
    }
}

async fn flag_collision(db: &mut PgConnection, session: &str, flag: &Value) -> Result<(), Error> {
    // The append-only owner event preserves the full history once this roster field is full.
    sqlx::query(
        "WITH history AS (
             SELECT CASE jsonb_typeof(reported_uuid_collision)
                 WHEN 'array' THEN reported_uuid_collision || jsonb_build_array($2::jsonb)
                 WHEN 'object' THEN jsonb_build_array(reported_uuid_collision, $2::jsonb)
                 ELSE jsonb_build_array($2::jsonb)
             END AS receipts FROM checklist.sessions WHERE id=$1
         ) UPDATE checklist.sessions SET reported_uuid_collision=
             CASE WHEN octet_length(history.receipts::text) <= 16384 THEN history.receipts
                  ELSE reported_uuid_collision END,
             revision=revision+1 FROM history WHERE id=$1",
    )
    .bind(session)
    .bind(flag)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn record_location(
    db: &mut PgConnection,
    session: &str,
    proof: &ConversationProofTarget,
    binding: &BrokerBinding,
    (server, machine): (&str, &str),
) -> Result<(), Error> {
    let mut location = json!({
        "method":"native_delivery",
        "server_origin":server,
        "machine_id":machine,
        "provider":binding.provider,
        "workspace_id":binding.workspace_id,
        "root_ref":binding.root_ref,
        "native_installation":binding.native_installation,
        "worker_generation":proof.worker_generation
    });
    if let Some(signed) = &proof.signed_location {
        location["proof_level"] = json!("app_level");
        location["binding"] = json!(binding.conversation_proof_binding());
        location["app_cdhash"] = json!(signed.app_cdhash);
        location["workspace_device"] = json!(signed.workspace_device);
        location["workspace_inode"] = json!(signed.workspace_inode);
    }
    sqlx::query(
        "UPDATE checklist.sessions SET reported_conversation_uuid=$2,conversation_proof_location=$3
         WHERE id=$1",
    )
    .bind(session)
    .bind(proof.reported_uuid)
    .bind(location)
    .execute(db)
    .await?;
    Ok(())
}
