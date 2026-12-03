use super::*;
use checklist_domain::authority::{Lane, Scopes};
use ring::digest::{SHA256, digest};

fn digest_value(batch: &Value) -> Result<String> {
    let mut value = batch.clone();
    value
        .as_object_mut()
        .ok_or(Error::Conflict)?
        .remove("digest");
    let bytes = serde_jcs::to_vec(&value).map_err(|_| Fault::Store(Error::Conflict))?;
    Ok(digest(&SHA256, &bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn verify_digest(batch: &Value) -> Result<()> {
    if batch["digest"].as_str() != Some(digest_value(batch)?.as_str()) {
        return Err(Fault::code("EVIDENCE_STALE"));
    }
    Ok(())
}

async fn persist(db: &mut PgConnection, batch: &Value) -> Result<()> {
    let mut details = batch.clone();
    let details_object = details.as_object_mut().ok_or(Error::Conflict)?;
    details_object.remove("members");
    details_object.remove("digest");
    sqlx::query(
        "INSERT INTO checklist.batches(project_id,id,revision,triage_id,phase,policy_revision,
         triage_revision,digest,created_at,details)
         VALUES ($1,$2,1,$3,$4,$5,$6,decode($7,'hex'),($8->>'created_at')::timestamptz,$8)",
    )
    .bind(id(&batch["project_id"])?)
    .bind(id(&batch["id"])?)
    .bind(id(&batch["triage_id"])?)
    .bind(string(&batch["phase"], 20, false)?)
    .bind(integer(&batch["policy_revision"])?)
    .bind(integer(&batch["triage_revision"])?)
    .bind(string(&batch["digest"], 64, false)?)
    .bind(details)
    .execute(&mut *db)
    .await?;
    for (ordinal, member) in batch["members"]
        .as_array()
        .ok_or(Error::Conflict)?
        .iter()
        .enumerate()
    {
        sqlx::query(
            "INSERT INTO checklist.batch_members(project_id,batch_id,ordinal,task_id,expected_revision,snapshot)
             VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(id(&batch["project_id"])?)
        .bind(id(&batch["id"])?)
        .bind(ordinal as i32)
        .bind(id(&member["task_id"])?)
        .bind(integer(&member["task_revision"])?)
        .bind(member)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

pub(super) async fn create(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<TransactionWork<Value>> {
    let project = &prepared.project;
    let triage = id(&args["triage_id"])?;
    let group: Value = sqlx::query_scalar(
        "SELECT details || jsonb_build_object('id',id,'key',key,'name',name,'revision',revision,'archived',archived)
         FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(triage)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| Fault::code("NOT_FOUND"))?;
    revision(args, integer(&group["revision"])?)?;
    if group["archived"] == true {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let phase = string(&args["phase"], 20, false)?;
    if !matches!(phase, "implementation" | "review") {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let selected = members(&args["tasks"])?;
    let ids = unique_tasks(selected, "task_id")?;
    let current: BTreeSet<String> = sqlx::query_scalar(
        "SELECT task_id::text FROM checklist.triage_memberships
         WHERE project_id=$1 AND triage_id=$2 AND exited_at IS NULL",
    )
    .bind(project)
    .bind(triage)
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .collect();
    if !ids.is_subset(&current) {
        return Err(Fault::code("REVISION_CONFLICT"));
    }
    if args.get("checks").is_some_and(|checks| !checks.is_array())
        || (!files.is_empty() && files.len() != selected.len())
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let settings = crate::projects::project(db, project).await?;
    let mut frozen = Vec::with_capacity(selected.len());
    for (n, member) in selected.iter().enumerate() {
        let allowed = ["task_id", "expected_revision", "file_scopes", "lane_scopes"];
        let review = [
            "review_request_id",
            "target_manifest_id",
            "gate",
            "key",
            "contributor_session_ids",
        ];
        if member.as_object().is_none_or(|object| {
            object.keys().any(|key| {
                !(allowed.contains(&key.as_str())
                    || phase == "review" && review.contains(&key.as_str()))
            })
        }) {
            return Err(Fault::code("INVALID_INPUT"));
        }
        integer(&member["expected_revision"])?;
        let task = tickets::raw(db, project, id(&member["task_id"])?).await?;
        revision(member, integer(&task["revision"])?)?;
        if member.get("key").is_some_and(|key| key != &task["key"]) {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let proof = files.get(n).copied().flatten();
        let supplied_files = member
            .get("file_scopes")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let supplied_files = supplied_files
            .as_array()
            .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        if (!supplied_files.is_empty() && proof.is_none())
            || proof.is_some_and(|proof| proof.files().len() != supplied_files.len())
        {
            return Err(Fault::code("FILE_ACCESS_REQUIRED"));
        }
        let lanes: Vec<Lane> = serde_json::from_value(
            member
                .get("lane_scopes")
                .cloned()
                .unwrap_or_else(|| json!([])),
        )
        .map_err(|_| Fault::code("INVALID_INPUT"))?;
        let scopes = Scopes {
            files: proof.map_or_else(Vec::new, |proof| proof.files().to_vec()),
            lanes,
        };
        scopes.validate().map_err(Fault::code)?;
        let membership: Value = sqlx::query_scalar(
            "SELECT details || jsonb_build_object('id',id,'task_id',task_id,'joined_at',joined_at)
             FROM checklist.triage_memberships WHERE project_id=$1 AND triage_id=$2 AND task_id=$3 AND exited_at IS NULL",
        ).bind(project).bind(triage).bind(id(&task["id"])?).fetch_one(&mut *db).await?;
        let mut snapshot = json!({"task_id":task["id"],"key":task["key"],"title":task["title"],
            "task_revision":task["revision"],"acceptance_revision":task.get("acceptance_revision").unwrap_or(&json!(1)),
            "membership":membership,"file_scopes":scopes.files,"lane_scopes":scopes.lanes,
            "policy_revision":settings["policy_revision"],"policy_snapshot":settings["policy"]});
        if phase == "review" {
            let request: Value = sqlx::query_scalar(
                "SELECT details || jsonb_build_object('id',id,'revision',revision,'task_id',task_id,
                 'manifest_id',manifest_id,'gate',gate,'state',state) FROM checklist.review_requests
                 WHERE project_id=$1 AND id=$2",
            ).bind(project).bind(id(&member["review_request_id"])?).fetch_optional(&mut *db).await?
             .ok_or_else(|| Fault::code("NOT_FOUND"))?;
            let manifest: Value = sqlx::query_scalar(
                "SELECT jsonb_build_object('id',id,'task_id',task_id,'revision',revision,'digest',encode(digest,'hex'))
                 FROM checklist.manifests WHERE project_id=$1 AND id=$2",
            ).bind(project).bind(id(&member["target_manifest_id"])?).fetch_optional(&mut *db).await?
             .ok_or_else(|| Fault::code("NOT_FOUND"))?;
            let gate = string(&member["gate"], 200, false)?;
            if request["task_id"] != task["id"]
                || manifest["task_id"] != task["id"]
                || request["manifest_id"] != manifest["id"]
                || request["gate"] != gate
            {
                return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
            }
            snapshot["review_request_id"] = request["id"].clone();
            snapshot["review_request_revision"] = request["revision"].clone();
            snapshot["target_manifest_id"] = manifest["id"].clone();
            snapshot["manifest_revision"] = manifest["revision"].clone();
            snapshot["manifest_digest"] = manifest["digest"].clone();
            snapshot["gate"] = json!(gate);
        }
        frozen.push(snapshot);
    }
    let now: Value = sqlx::query_scalar("SELECT to_jsonb(statement_timestamp())")
        .fetch_one(&mut *db)
        .await?;
    let mut batch = json!({"id":new_id(),"project_id":project,"triage_id":triage,
        "triage_key":group["key"],"triage_name":group["name"],"triage_revision":group["revision"],
        "phase":phase,"policy_revision":settings["policy_revision"],"policy_snapshot":settings["policy"],
        "members":frozen,"checks":args.get("checks").cloned().unwrap_or_else(|| json!([])),
        "revision":1,"prepared_by":actor(subject).principal,"created_at":now});
    batch["digest"] = json!(digest_value(&batch)?);
    // Rehearse the whole normalized selection, including real reservations and
    // independence, under one rollback-only internal dispatch.
    let mut rehearsal = db.begin().await?;
    let rehearsed = async {
        persist(&mut rehearsal, &batch).await?;
        dispatch(&mut rehearsal, prepared, &batch, subject, files).await
    }
    .await;
    rehearsal.rollback().await?;
    let rehearsed = rehearsed?;
    for (n, claim) in rehearsed.outcome["claims"]
        .as_array()
        .ok_or(Error::Conflict)?
        .iter()
        .enumerate()
    {
        for field in ["policy_revision", "policy_snapshot"] {
            if let Some(value) = claim.get(field) {
                batch["members"][n][field] = value.clone();
            }
        }
    }
    batch["digest"] = json!(digest_value(&batch)?);
    persist(db, &batch).await?;
    let mut work = TransactionWork::new(projection::project(db, &batch).await?);
    event(
        &mut work,
        &batch,
        subject,
        "batch_prepared",
        json!({"batch_id":batch["id"],
        "digest":batch["digest"],"triage_revision":batch["triage_revision"],"task_ids":ids}),
    )?;
    Ok(work)
}

pub(super) async fn claim(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    args: &Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<TransactionWork<Value>> {
    not_discarded(db, batch).await?;
    verify_digest(batch)?;
    if related(db, batch, "batch_claim").await?.is_some() {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    let historical: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.attempts WHERE project_id=$1 AND details->>'batch_id'=$2)",
    ).bind(&prepared.project).bind(id(&batch["id"])?).fetch_one(&mut *db).await?;
    if historical {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    let requested_policy = integer(&args["policy_revision"])
        .map_err(|_| Fault::Rule("INVALID_INPUT", json!({"field":"policy_revision"})))?;
    let settings = crate::projects::project(db, &prepared.project).await?;
    if requested_policy != integer(&batch["policy_revision"])?
        || settings["policy_revision"] != batch["policy_revision"]
    {
        return Err(Fault::code("POLICY_CHANGED"));
    }
    for member in batch["members"].as_array().ok_or(Error::Conflict)? {
        let task = tickets::raw(db, &prepared.project, id(&member["task_id"])?).await?;
        revision(
            &json!({"expected_revision":member["task_revision"]}),
            integer(&task["revision"])?,
        )?;
        if task.get("acceptance_revision").unwrap_or(&json!(1)) != &member["acceptance_revision"] {
            return Err(Fault::code("EVIDENCE_STALE"));
        }
        if batch["phase"] == "review" {
            let target: Option<(i64, String, i64)> = sqlx::query_as(
                "SELECT q.revision::bigint,encode(m.digest,'hex'),m.revision::bigint
                 FROM checklist.review_requests q JOIN checklist.manifests m
                 ON m.project_id=q.project_id AND m.task_id=q.task_id AND m.id=q.manifest_id
                 WHERE q.project_id=$1 AND q.id=$2 AND q.task_id=$3 AND m.id=$4 AND q.gate=$5",
            )
            .bind(&prepared.project)
            .bind(id(&member["review_request_id"])?)
            .bind(id(&member["task_id"])?)
            .bind(id(&member["target_manifest_id"])?)
            .bind(string(&member["gate"], 200, false)?)
            .fetch_optional(&mut *db)
            .await?;
            if target.as_ref().is_none_or(|(request, digest, manifest)| {
                member["review_request_revision"].as_i64() != Some(*request)
                    || member["manifest_revision"].as_i64() != Some(*manifest)
                    || member["manifest_digest"].as_str() != Some(digest)
            }) {
                return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
            }
        }
    }
    dispatch(db, prepared, batch, subject, files).await
}

async fn dispatch(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<TransactionWork<Value>> {
    let selected = batch["members"].as_array().ok_or(Error::Conflict)?;
    if !files.is_empty() && files.len() != selected.len() {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    let mut allocated = json!({});
    for member in selected {
        allocated[id(&member["task_id"])?] = json!(new_id());
    }
    let receipt = new_id();
    let mut dispatch = json!({"batch_id":batch["id"],"batch_digest":batch["digest"],
        "attempt_ids":allocated,"principal":actor(subject).principal});
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,parent_id,actor,created_at,details)
         VALUES ($1,$2,'batch_claim',1,$3,$4,statement_timestamp(),$5)",
    ).bind(&receipt).bind(&prepared.project).bind(id(&batch["id"])?)
     .bind(actor(subject).principal).bind(&dispatch).execute(&mut *db).await?;
    let mut work = TransactionWork::new(context(batch));
    let mut claims = Vec::with_capacity(selected.len());
    for (n, member) in selected.iter().enumerate() {
        let proof = files.get(n).copied().flatten();
        let frozen_files = member["file_scopes"].as_array().ok_or(Error::Conflict)?;
        if (!frozen_files.is_empty() && proof.is_none())
            || proof.is_some_and(|proof| {
                serde_json::to_value(proof.files()).ok().as_ref() != Some(&member["file_scopes"])
            })
        {
            return Err(Fault::code("FILE_ACCESS_REQUIRED"));
        }
        let mut input = json!({"task_id":member["task_id"],"expected_revision":member["task_revision"],
            "phase":batch["phase"],"policy_revision":batch["policy_revision"],
            "file_scopes":member["file_scopes"],"lane_scopes":member["lane_scopes"]});
        for key in ["review_request_id", "target_manifest_id", "gate"] {
            if let Some(value) = member.get(key) {
                input[key] = value.clone();
            }
        }
        if batch["phase"] == "review" {
            super::super::targets::validate_claim_target_with_archives(db, &prepared.project, &input, subject, &prepared.archives)
                .await
                .map_err(fault)?;
        }
        let authority = prepared.authority.get(n).ok_or(Error::Conflict)?;
        let claimed =
            if batch["phase"] == "implementation" && matches!(subject, Subject::Agent { .. }) {
                authority::apply_frozen_claim(
                    db,
                    authority,
                    &input,
                    borrowed(subject),
                    proof,
                    &authority::FrozenClaim {
                        batch: id(&batch["id"])?,
                        digest: string(&batch["digest"], 64, false)?,
                        attempt: id(&allocated[id(&member["task_id"])?])?,
                    },
                )
                .await
                .map_err(fault)?
            } else {
                authority::apply(
                    db,
                    authority,
                    "work_claim",
                    &input,
                    borrowed(subject),
                    proof,
                )
                .await
                .map_err(fault)?
            };
        let mut claim = merge(&mut work, claimed);
        let attempt = id(&claim["id"])?.to_owned();
        if batch["phase"] == "review" {
            claim["review_requirement_snapshot"] =
                super::super::pin_review_requirements(db, &prepared.project, &attempt, subject)
                    .await
                    .map_err(fault)?;
        }

        sqlx::query("UPDATE checklist.attempts SET details=details || $3::jsonb WHERE project_id=$1 AND id=$2")
            .bind(&prepared.project).bind(&attempt)
            .bind(json!({"batch_id":batch["id"],"batch_digest":batch["digest"]}))
            .execute(&mut *db).await?;
        dispatch["attempt_ids"][id(&member["task_id"])?] = json!(attempt);
        claim["task_id"] = member["task_id"].clone();
        claim["batch_id"] = batch["id"].clone();
        claim["key"] = member["key"].clone();
        claim["title"] = member["title"].clone();
        claims.push(claim);
    }
    sqlx::query("UPDATE checklist.workflow_records SET details=$3 WHERE project_id=$1 AND id=$2")
        .bind(&prepared.project)
        .bind(&receipt)
        .bind(dispatch)
        .execute(&mut *db)
        .await?;
    work.outcome["claim_id"] = json!(receipt);
    work.outcome["digest"] = batch["digest"].clone();
    work.outcome["claims"] = json!(claims);
    work.outcome["triage_effect"] = json!("retained_by_batch_workflow");
    event(
        &mut work,
        batch,
        subject,
        "batch_claimed",
        json!({"batch_id":batch["id"],
        "claim_id":receipt,"attempt_ids":claims.iter().map(|claim| claim["id"].clone()).collect::<Vec<_>>()}),
    )?;
    Ok(work)
}

pub(super) async fn discard(
    db: &mut PgConnection,
    _prepared: &Prepared,
    batch: &Value,
    args: &Value,
    subject: &Subject<'_>,
) -> Result<TransactionWork<Value>> {
    let reason = string(&args["reason"], 16000, false)?.trim();
    let claimed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.workflow_records WHERE project_id=$1 AND family='batch_claim' AND parent_id=$2)
         OR EXISTS(SELECT 1 FROM checklist.attempts WHERE project_id=$1 AND details->>'batch_id'=$2)",
    ).bind(id(&batch["project_id"])?).bind(id(&batch["id"])?).fetch_one(&mut *db).await?;
    if claimed {
        return Err(Fault::code("BATCH_ALREADY_CLAIMED"));
    }
    let mut work = TransactionWork::new(Value::Null);
    if related(db, batch, "batch_disposition").await?.is_none() {
        let author = actor(subject);
        let disposition_id = new_id();
        let now: Value = sqlx::query_scalar("SELECT to_jsonb(statement_timestamp())")
            .fetch_one(&mut *db)
            .await?;
        let disposition = json!({"id":disposition_id,"project_id":batch["project_id"],
            "batch_id":batch["id"],"batch_digest":batch["digest"],
            "triage_id":batch["triage_id"],"disposition":"discarded","actor":author.principal,
            "session_id":if author.proof.is_some() { "human" } else { &author.issuer },
            "reason":reason,"created_at":now,"revision":1});
        sqlx::query(
            "INSERT INTO checklist.workflow_records(id,project_id,family,revision,parent_id,state,actor,created_at,details)
             VALUES ($1,$2,'batch_disposition',1,$3,'discarded',$4,statement_timestamp(),$5)",
        ).bind(disposition_id).bind(id(&batch["project_id"])?).bind(id(&batch["id"])?)
         .bind(&author.principal).bind(&disposition).execute(&mut *db).await?;
        event(&mut work, batch, subject, "batch_discarded", disposition)?;
    }
    work.outcome = projection::project(db, batch).await?;
    Ok(work)
}
