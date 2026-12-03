use super::*;

pub(super) async fn approve(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let kind = args["kind"].as_str().ok_or_else(|| rule("INVALID_INPUT"))?;
    let mut pending = Approval::default();
    let mut body = if kind == "project" {
        sqlx::query("SELECT id FROM checklist.projects WHERE id=$1 FOR SHARE")
            .bind(project)
            .fetch_one(&mut *db)
            .await?;
        let current = ProjectContext::read(db, project).await?;
        let rev = current.revision;
        if args["expected_project_revision"] != rev {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_revision":rev}),
            ));
        }
        check_project_round(db, project, args, auth, &current).await?;
        if !current.approval_required() {
            return Ok(match current.prior {
                Some(prior) => prior.body,
                None => json!({"state":"unchanged","approved_context":current.body}),
            });
        }
        pending.refs.push(json!({"type":"project","id":project}));
        json!({"kind":"project_approval","project_revision":rev,"approved_context":current.body,
            "signature":current.digest})
    } else if matches!(kind, "rubric" | "direction") {
        instruction(db, project, args, kind, &mut pending).await?
    } else {
        return Err(rule("INVALID_INPUT"));
    };
    body["approval_scope"] = json!(if kind == "project" {
        "project"
    } else {
        "instruction"
    });
    let source = new_record(media::CONTEXT, project, body, pending.refs, auth);
    media::insert_record(db, &source, auth.proof).await?;
    mark_attention(
        db,
        project,
        &source,
        &pending.affected,
        pending.supersedes.as_ref(),
        auth,
    )
    .await?;
    Ok(source.body)
}

#[derive(Default)]
struct Approval {
    refs: Vec<Value>,
    affected: BTreeSet<String>,
    supersedes: Option<Record>,
}
async fn instruction(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    kind: &str,
    pending: &mut Approval,
) -> Result<Value, Fault> {
    let mut fields = json!({"kind":"instruction","instruction_kind":kind,
            "body":text(&args["body"], 16000).map_err(rule)?});
    if let Some(id) = args.get("type_id") {
        let definition = get(db, project, media::TYPE, id).await?;
        pending.refs.push(definition.reference());
        fields["type_id"] = id.clone();
    }
    if args.get("round_id").is_some() {
        let round = round(db, project, args).await?;
        if fields["type_id"].is_string() && fields["type_id"] != round.body["type_id"] {
            return Err(rule("INVALID_INPUT"));
        }
        fields["type_id"] = round.body["type_id"].clone();
        fields["round_id"] = json!(round.id());
        pending.refs.push(round.reference());
    }
    instruction_items(db, project, args, &mut fields, pending).await?;
    fields["signature"] = json!(media::canonical::signature(&fields));
    instruction_supersession(db, project, args, &mut fields, pending).await?;
    Ok(fields)
}
async fn instruction_items(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    fields: &mut Value,
    pending: &mut Approval,
) -> Result<(), Fault> {
    if args.get("item_ids").is_some() && !args["item_ids"].is_array() {
        return Err(rule("INVALID_INPUT"));
    }
    let mut items = BTreeSet::new();
    for id in array(&args["item_ids"]) {
        if !items.insert(entity(id).map_err(rule)?) || items.len() > 200 {
            return Err(rule("INVALID_INPUT"));
        }
        let selected = get(db, project, media::ITEM, id).await?;
        let round = round(db, project, &selected.body).await?;
        if !covers(fields, &round, None) {
            return Err(rule("INVALID_INPUT"));
        }
        pending.affected.insert(round.id().to_owned());
        pending.refs.push(selected.reference());
    }
    fields["item_ids"] = json!(array(&args["item_ids"]));
    Ok(())
}
async fn instruction_supersession(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    fields: &mut Value,
    pending: &mut Approval,
) -> Result<(), Fault> {
    if let Some(id) = args.get("supersedes_id") {
        let prior = get(db, project, media::CONTEXT, id).await?;
        let used: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM checklist.media_records
                WHERE project_id=$1 AND family='media_review_context' AND details->>'supersedes_id'=$2)")
                .bind(project).bind(prior.id()).fetch_one(&mut *db).await?;
        if used || prior.body["kind"] != "instruction" {
            return Err(rule("REVISION_CONFLICT"));
        }
        fields["supersedes_id"] = json!(prior.id());
        fields["instruction_id"] = prior.body["instruction_id"].clone();
        pending.refs.push(prior.reference());
        for old in array(&prior.body["item_ids"]) {
            let old = get(db, project, media::ITEM, old).await?;
            pending
                .affected
                .insert(string(&old.body["round_id"])?.into());
        }
        pending.supersedes = Some(prior);
    } else {
        fields["instruction_id"] = json!(Uuid::new_v4());
    }
    Ok(())
}
async fn mark_attention(
    db: &mut PgConnection,
    project: &str,
    source: &Record,
    affected: &BTreeSet<String>,
    supersedes: Option<&Record>,
    auth: &Admission,
) -> Result<(), Fault> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.media_records WHERE project_id=$1 AND family='media_round'
         AND state IN ('draft','open') ORDER BY id LIMIT $2",
    )
    .bind(project)
    .bind(MAX_CONTEXT_ROUNDS + 1)
    .fetch_all(&mut *db)
    .await?;
    if ids.len() as i64 > MAX_CONTEXT_ROUNDS {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    for id in ids {
        let mut round = media::get_record(db, project, media::ROUND, &id).await?;
        let round_wide = |source: &Record| {
            array(&source.body["item_ids"]).is_empty() && covers(&source.body, &round, None)
        };
        if !affected.contains(round.id())
            && !round_wide(source)
            && !supersedes.is_some_and(round_wide)
        {
            continue;
        }
        let attention = new_record(
            media::ATTENTION,
            project,
            json!({"round_id":round.id(),"state":"pending","source_id":source.id()}),
            vec![round.reference(), source.reference()],
            auth,
        );
        media::insert_record(db, &attention, auth.proof).await?;
        let mut ids = array(&round.body["attention_ids"]).to_vec();
        ids.push(json!(attention.id()));
        round.body["attention_ids"] = json!(ids);
        round.append_reference(&attention)?;
        media::replace_head(db, &mut round).await?;
    }
    Ok(())
}

async fn check_project_round(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    current: &ProjectContext,
) -> Result<(), Fault> {
    if args.get("round_id").is_some() {
        let selected = round(db, project, args).await?;
        if args["expected_round_revision"] != selected.revision() {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_revision":selected.revision()}),
            ));
        }
        if selected.body["state"] != "draft"
            || args["observed_context_token"] != media::rounds::token(db, &selected, auth).await?
            || args["context_id"] != current.target_id()
            || args["context_sha256"] != current.digest
        {
            return Err(rule("MEDIA_CONTEXT_CHANGED"));
        }
    }
    Ok(())
}
