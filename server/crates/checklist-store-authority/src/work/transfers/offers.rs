use super::*;
use crate::projects::new_id;

pub(in crate::work) async fn withdraw(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    args: &Value,
) -> Result<Value> {
    if args["action"] != "withdraw" {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let offer = offer(db, work.project, "work_handoff", args).await?;
    let source = attempts::load(db, work.project, &offer.source).await?;
    if !source.bound_to(work.worker()?) {
        return Err(Fault::code("FORBIDDEN"));
    }
    checklist_store_projects::revision(args, offer.revision)?;
    if offer.state != "offered" {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    let reason = required_text(args, "reason", 4000)?;
    let change = json!({"reason":reason,"withdrawn_by":work.actor.principal});
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.handoffs SET state='withdrawn',revision=revision+1,details=details || $3::jsonb
         WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(work.project)
    .bind(&offer.id)
    .bind(change)
    .fetch_one(db)
    .await?;
    work.event(
        "work_handoff_withdrawn",
        revision,
        json!({"offer_id":offer.id,"action":"withdraw","reason":reason}),
    );
    Ok(
        json!({"id":offer.id,"project_id":work.project,"task_id":work.task,"attempt_id":source.id,
        "state":"withdrawn","transfer_kind":"withdrawn_transfer","revision":revision,"reason":reason}),
    )
}
pub(super) async fn delegation(
    db: &mut PgConnection,
    work: &Work<'_>,
    source: &Attempt,
    scopes: &Scopes,
    offer: &str,
    details: &mut Value,
) -> Result<()> {
    let (inline, payload) = encode_delegation(db, scopes).await?;
    if let Some(inline) = inline {
        details["scopes"] = inline;
    }
    sqlx::query(
            "INSERT INTO checklist.workflow_records(project_id,id,task_id,family,revision,parent_id,state,actor,created_at,details,payload_id)
             VALUES ($1,$2,$3,'delegation',1,$4,'offered',$5,statement_timestamp(),$6,$7)",
        ).bind(work.project).bind(offer).bind(work.task).bind(&source.id).bind(&work.actor.principal)
          .bind(&*details).bind(payload).execute(&mut *db).await?;
    details["file_scopes"] = json!(
        scopes
            .files
            .iter()
            .map(|s| json!({"path":s.canonical_path,
            "canonical_key":s.canonical_path,"declared_path":s.declared_path,"access":s.access}))
            .collect::<Vec<_>>()
    );
    details["lane_scopes"] = json!(scopes.lanes);

    Ok(())
}

pub(in crate::work) async fn create_offer(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    method: &str,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> Result<Value> {
    let (source, ancestors) = offering_attempt(db, work, args).await?;
    let child = method == "work_delegate";
    let target = recipient(db, work, &source, args, child).await?;
    let offer = new_id();
    let mut details = offer_details(&target, args, child)?;
    persist_offer_kind(db, work, (&source, &ancestors, &target, &offer), (child, args, proof), &mut details).await?;
    work.event(method, work.ticket["revision"].as_i64().ok_or(Error::Conflict)?, json!({"offer_id":offer}));
    finalize_offer_details(db, work, (&source.id, &offer, &target, child), &mut details).await?;
    Ok(details)
}

async fn persist_offer_kind(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    (source, ancestors, target, offer): (&Attempt, &[Attempt], &Binding, &str),
    (child, args, proof): (bool, &Value, Option<&VerifiedFiles>),
    details: &mut Value,
) -> Result<()> {
    if child {
        let scopes = bounded_scopes(db, work, source, ancestors, scope_input(args, proof, Scopes::default())?).await?;
        delegation(db, work, source, &scopes, offer, details).await
    } else {
        revalidate_handoff(work, source, target, args)?;
        handoff(db, work, source, target, offer, details).await
    }
}

async fn finalize_offer_details(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    (attempt_id, offer, target, child): (&str, &str, &Binding, bool),
    details: &mut Value,
) -> Result<()> {
    details.as_object_mut().expect("offer details").extend(serde_json::Map::from_iter([
        ("id".into(), json!(offer)),
        ("attempt_id".into(), json!(attempt_id)),
        ("task_id".into(), json!(work.task)),
        ("project_id".into(), json!(work.project)),
        ("state".into(), json!("offered")),
        ("revision".into(), json!(1)),
    ]));
    if !child {
        details["transfer_kind"] = json!("proposed_transfer");
        details[TRANSFER_NOTICE_KEY] = offer_notice(db, work, target, details).await?;
    }
    Ok(())
}

fn revalidate_handoff(work: &Work<'_>, source: &Attempt, target: &Binding, args: &Value) -> Result<()> {
    if args.get("expected_revision").is_some() {
        arg_revision(args, &work.ticket)?;
    }
    if let Some(raw) = args.get("expected_attempt_revision") {
        let exp = raw.as_i64().filter(|&v| v >= 1).ok_or_else(|| Fault::Rule("INVALID_INPUT", json!({"field":"expected_attempt_revision"})))?;
        if exp != source.revision {
            return Err(Fault::Rule("REVISION_CONFLICT", json!({"field":"expected_attempt_revision","expected":exp,"actual":source.revision})));
        }
    }
    if let Some(raw) = args.get("expected_target_generation") {
        let exp = raw.as_i64().filter(|&v| v >= 1).ok_or_else(|| Fault::Rule("INVALID_INPUT", json!({"field":"expected_target_generation"})))?;
        if exp != target.generation {
            return Err(Fault::Rule("TARGET_CHANGED", json!({"field":"expected_target_generation","expected":exp,"actual":target.generation})));
        }
    }
    Ok(())
}

async fn offering_attempt(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
) -> Result<(Attempt, Vec<Attempt>)> {
    let source = attempts::authenticate(db, work, args).await?;
    if source.phase != "implementation" {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    attempts::live_for_transfer(db, work, &source).await?;
    let ancestors = attempts::live_ancestors(db, work, &source).await?;
    Ok((source, ancestors))
}

fn offer_details(target: &Binding, args: &Value, child: bool) -> Result<Value> {
    let mut details = json!({"target_workspace_id":target.workspace,
        "target_workspace_revision":target.workspace_revision,"target_installation":target.installation,
        "target_session_id":target.session});
    if child {
        details["target_generation"] = json!(target.generation);
        details["target_domain"] = json!(target.domain);
        if let Some(brief) = args.get("brief") {
            details["brief"] = json!(checklist_store_projects::string(brief, 65536, true)?);
        }
    } else {
        let summary = required_text(args, "summary", 32000)?;
        let token = args["claim_token"].as_str();
        checklist_store_projects::checkpoint::reject_credentials_with_token(summary, "summary", token)?;
        details["summary"] = json!(summary);
        attach_handoff_details(&mut details, args, token)?;
    }
    Ok(details)
}

fn attach_handoff_details(details: &mut Value, args: &Value, token: Option<&str>) -> Result<()> {
    let Some(extra) = args.get("handoff_details").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let bytes = serde_json::to_string(extra).map_err(|_| Error::InvalidInput)?;
    if !extra.is_object() || bytes.len() > 16_384 {
        return Err(Fault::Rule("INVALID_INPUT", json!({"field":"handoff_details","expected":"JSON object up to 16384 bytes"})));
    }
    checklist_store_projects::checkpoint::reject_credentials_with_token(&bytes, "handoff_details", token)?;
    details["handoff_details"] = extra.clone();
    Ok(())
}

async fn offer_notice(
    db: &mut PgConnection,
    work: &Work<'_>,
    target: &Binding,
    offer: &Value,
) -> Result<Value> {
    let label = work.actor.display(db, work.project).await?;
    let body = format!(
        "{label} offered you the handoff of this ticket's implementation claim (offer {}). Summary: {}\nAccept it with work_handoff_accept and expected_revision 1 to take over the claim.",
        offer["id"].as_str().unwrap_or_default(),
        offer["summary"].as_str().unwrap_or_default()
    );
    let recipient = TransferRecipient {
        session_id: target.session.clone(),
        generation: target.generation,
        attempt_id: None,
    };
    notice(work, TransferKind::HandoffOffer, vec![recipient], body)
}

async fn recipient(
    db: &mut PgConnection,
    work: &Work<'_>,
    source: &Attempt,
    args: &Value,
    child: bool,
) -> Result<Binding> {
    let field = if child {
        "child_session_id"
    } else {
        "target_session_id"
    };
    let id = id(&args[field])?;
    if source.session.as_deref() == Some(id) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let target = super::super::binding(db, work.project, id).await?;
    claims::eligible(work, &target, "implementation")?;
    Ok(target)
}

async fn bounded_scopes(
    db: &mut PgConnection,
    work: &Work<'_>,
    source: &Attempt,
    ancestors: &[Attempt],
    scopes: Scopes,
) -> Result<Scopes> {
    require_child_capacity(db, work, source, ancestors).await?;
    let bound = attempts::scopes(db, work.project, &source.id, false).await?;
    if !bound.encloses(&scopes) {
        return Err(Fault::code("SCOPE_CONFLICT"));
    }
    Ok(scopes)
}

async fn handoff(
    db: &mut PgConnection,
    work: &Work<'_>,
    source: &Attempt,
    target: &Binding,
    offer: &str,
    details: &Value,
) -> Result<()> {
    attempts::require_no_writable_children(db, work.project, source).await?;
    attempts::require_no_source(db, work.project, source).await?;
    sqlx::query(
            "INSERT INTO checklist.handoffs (project_id,id,revision,task_id,from_attempt_id,target_session_id,target_generation,target_domain,state,created_at,details)
             VALUES ($1,$2,1,$3,$4,$5,$6,$7,'offered',statement_timestamp(),$8)",
        ).bind(work.project).bind(offer).bind(work.task).bind(&source.id).bind(&target.session).bind(target.generation)
          .bind(&target.domain).bind(details).execute(&mut *db).await?;
    Ok(())
}
