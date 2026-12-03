use super::*;

pub(in crate::review) fn applicable_decisions(work: &Review<'_>) -> Result<Vec<Value>> {
    let kind = work.ticket["kind"].as_str().unwrap_or("work");
    let tags = work.ticket["tag_ids"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let pins = input(array(&work.settings, "pinned_decisions", 100))?;
    let mut selected = Vec::new();
    for (index, pin) in pins.iter().enumerate() {
        if let Some(body) = pin.as_str() {
            selected.push(json!({"id":format!("legacy-{index}"),"body":body,"revision":1}));
            continue;
        }
        let kinds = input(array(pin, "task_kinds", 100))?;
        let required_tags = input(array(pin, "tag_ids", 100))?;
        if (kinds.is_empty() || kinds.iter().any(|value| value == kind))
            && (required_tags.is_empty() || required_tags.iter().any(|tag| tags.contains(tag)))
        {
            selected.push(pin.clone());
        }
    }
    Ok(selected)
}

pub(in crate::review) fn contract(
    work: &Review<'_>,
    manifest: &Manifest,
    attempt: Option<&attempts::Attempt>,
) -> Result<Value> {
    fn row(id: String, text: &str, kind: &str) -> Value {
        json!({"id":id,"text":text,"kind":kind,"sha256":Digest::hash(text.as_bytes())})
    }
    let acceptance: Vec<_> = input(array(&work.ticket, "acceptance", 1_000))?
        .iter()
        .enumerate()
        .map(|(i, v)| {
            Ok(row(
                format!("acceptance:{i}"),
                input(super::super::validation::text(v, 16_000))?,
                "acceptance",
            ))
        })
        .collect::<Result<_>>()?;
    let mut requirements = Vec::new();
    if let Some(brief) = work.settings["brief"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    {
        requirements.push(row("project:brief".into(), brief, "project_brief"));
    }
    for decision in applicable_decisions(work)? {
        let id = text(&decision, "id", 512)?;
        requirements.push(row(
            format!("project:decision:{id}"),
            text(&decision, "body", 64_000)?,
            "approved_project_decision",
        ));
    }
    let instructions = manifest.details["evidence"]["source_capture"]["instruction_refs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut policy = policy_for(&work.ticket, &work.settings["policy"]);
    if let Some(fields) = policy.as_object_mut() {
        fields.remove("review_requirements");
    }
    let (rubric, state) = super::super::requirements::applied(work, attempt)?;
    let rule = &rubric["requirement"];
    for check in input(array(rule, "checks", 20))? {
        let id = check["id"].as_str().ok_or(Error::Conflict)?;
        requirements.push(row(
            format!("project:review-check:{}", Digest::hash(id.as_bytes())),
            super::super::requirements::exact_text(&check["text"], 2_000)?,
            "review_check",
        ));
    }
    requirements.push(row(
        "project:review-reject-bar".into(),
        super::super::requirements::exact_text(&rule["reject_bar"], 4_000)?,
        "review_reject_bar",
    ));
    let mut value = json!({"version":2,"task_id":work.task,"manifest_id":manifest.id,
        "acceptance_revision":manifest.acceptance_revision,"acceptance":acceptance,"project_requirements":requirements,
        "project_instruction_refs":instructions,"review_policy":policy,"review_requirements":rubric,
        "review_requirements_state":state,"project_brief_revision":work.settings["brief_revision"],
        "project_decisions_revision":work.settings["decisions_revision"]});
    value["sha256"] = json!(Digest::canonical(&value).map_err(|_| Error::InvalidInput)?);
    Ok(value)
}

pub async fn context(
    db: &mut PgConnection,
    project_id: &str,
    request: &str,
    args: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    context_with_archives(
        db,
        project_id,
        request,
        args,
        subject,
        &super::super::Archives::default(),
    )
    .await
}

pub async fn context_with_archives(
    db: &mut PgConnection,
    p: &str,
    request: &str,
    args: &Value,
    subject: &Subject<'_>,
    archives: &super::super::Archives,
) -> std::result::Result<Value, ReadError> {
    Ok(context_for_actor(
        db,
        p,
        request,
        args,
        ActorContext {
            actor: actor(subject),
            verified_owner_read: false,
            archives,
        },
    )
    .await?)
}

pub async fn owner_context_with_archives(
    db: &mut PgConnection,
    p: &str,
    request: &str,
    args: &Value,
    principal: &str,
    archives: &super::super::Archives,
) -> std::result::Result<Value, ReadError> {
    let actor = checklist_store_projects::Actor {
        principal: principal.into(),
        issuer: String::new(),
        generation: 0,
        key_version: 0,
        proof: None,
        command_id: String::new(),
    };
    Ok(context_for_actor(
        db,
        p,
        request,
        args,
        ActorContext {
            actor,
            verified_owner_read: true,
            archives,
        },
    )
    .await?)
}

struct ActorContext<'a> {
    actor: checklist_store_projects::Actor,
    verified_owner_read: bool,
    archives: &'a super::super::Archives,
}

async fn context_for_actor(
    db: &mut PgConnection,
    p: &str,
    request: &str,
    args: &Value,
    context: ActorContext<'_>,
) -> Result<Value> {
    let ActorContext {
        actor,
        verified_owner_read,
        archives,
    } = context;
    let request = load_request(db, p, request).await?;
    let mut work = Review::load(db, p, &request.task, actor).await?;
    work.archives = archives.clone();
    if !verified_owner_read {
        attempts::validate_actor(db, &work).await?;
    }
    if !matches!(request.state.as_str(), "queued" | "active" | "blocked")
        || args["task_id"] != request.task
        || args["target_manifest_id"] != request.manifest
        || args["gate"] != request.gate
        || request.gate == "human_approval"
    {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    let manifest = load_manifest(db, &work, &request.manifest).await?;
    let active = if let Some(id) = work.ticket["active_attempt_id"].as_str() {
        let attempt = attempts::load(db, p, id).await?;
        (attempt.phase == "review" && attempt.request.as_deref() == Some(&request.id))
            .then_some(attempt)
    } else {
        None
    };
    let contract = contract(&work, &manifest, active.as_ref())?;
    let mut requirement_state = json!({"state":if active.is_some() {"selection_required"} else {"claim_required"},
        "availability_evaluated":false});
    if args.get("evidence_refs").is_some() {
        let attempt = active.as_ref().ok_or_else(|| Fault::code("STALE_CLAIM"))?;
        attempt.live_top(&work.claim(), "review")?;
        if attempt.request.as_deref() != Some(&request.id)
            || attempt.session.as_deref() != Some(&work.actor.issuer)
            || attempt.generation != Some(work.actor.generation)
        {
            return Err(Fault::code("STALE_CLAIM"));
        }
        let refs = input(array(args, "evidence_refs", 100))?;
        requirement_state =
            super::super::verdicts::assess_rubric(db, &work, &manifest, attempt, &contract, refs)
                .await?;
    }
    let source_relevance = manifest.details["evidence"]["source_capture"]
        .get("relevance")
        .cloned()
        .unwrap_or_else(|| json!({"mode":"whole"}));
    Ok(
        json!({"task":work.ticket,"review_request":request.view(p),"target_manifest":manifest.view(p,&request.task)?,
        "acceptance_evidence":manifest.details["evidence"]["acceptance_evidence"],"review_contract":contract,
        "review_evidence_requirements":requirement_state,"source_relevance":source_relevance,
        "findings":super::super::findings::list(db,&work).await?}),
    )
}
