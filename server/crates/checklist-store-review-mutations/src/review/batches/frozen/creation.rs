use super::*;
struct Selection<'a> {
    triage: &'a str,
    group: Value,
    phase: &'a str,
    selected: &'a [Value],
    ids: BTreeSet<String>,
}
pub(in crate::review::batches) async fn create(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<TransactionWork<Value>> {
    let project = &prepared.project;
    let Selection {
        triage,
        group,
        phase,
        selected,
        ids,
    } = load_selection(db, project, args, files).await?;
    let settings = checklist_store_projects::project(db, project).await?;
    let mut frozen = Vec::with_capacity(selected.len());
    let snapshotter = Snapshot {
        project,
        triage,
        phase,
        settings: &settings,
    };
    for (n, member) in selected.iter().enumerate() {
        frozen.push(
            snapshotter
                .member(db, member, files.get(n).copied().flatten())
                .await?,
        );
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
    rehearse(db, prepared, &mut batch, subject, files).await?;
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

async fn load_selection<'a>(
    db: &mut PgConnection,
    project: &str,
    args: &'a Value,
    files: &[Option<&VerifiedFiles>],
) -> Result<Selection<'a>> {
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

    Ok(Selection {
        triage,
        group,
        phase,
        selected,
        ids,
    })
}
struct Snapshot<'a> {
    project: &'a str,
    triage: &'a str,
    phase: &'a str,
    settings: &'a Value,
}
impl Snapshot<'_> {
    async fn member(
        &self,
        db: &mut PgConnection,
        member: &Value,
        proof: Option<&VerifiedFiles>,
    ) -> Result<Value> {
        let (project, triage, phase, settings) =
            (self.project, self.triage, self.phase, self.settings);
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
        let scopes = member_scopes(member, proof)?;
        let membership: Value = sqlx::query_scalar(
            "SELECT details || jsonb_build_object('id',id,'task_id',task_id,'joined_at',joined_at)
             FROM checklist.triage_memberships WHERE project_id=$1 AND triage_id=$2 AND task_id=$3 AND exited_at IS NULL",
        ).bind(project).bind(triage).bind(id(&task["id"])?).fetch_one(&mut *db).await?;
        let mut snapshot = json!({"task_id":task["id"],"key":task["key"],"title":task["title"],
            "task_revision":task["revision"],"acceptance_revision":task.get("acceptance_revision").unwrap_or(&json!(1)),
            "membership":membership,"file_scopes":scopes.files,"lane_scopes":scopes.lanes,
            "policy_revision":settings["policy_revision"],"policy_snapshot":settings["policy"]});
        if phase == "review" {
            augment_review(db, project, member, &task, &mut snapshot).await?;
        }

        Ok(snapshot)
    }
}
fn member_scopes(member: &Value, proof: Option<&VerifiedFiles>) -> Result<Scopes> {
    let supplied_files = member
        .get("file_scopes")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let supplied_files = supplied_files
        .as_array()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if !supplied_files.is_empty() && proof.is_none() {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    if proof.is_some_and(|proof| proof.files().len() != supplied_files.len()) {
        return Err(Fault::Rule(
            "FILE_ACCESS_REQUIRED",
            json!({
                "reason": "file_scope_proof_invalid",
                "next_step": "Request a fresh proof matching the requested batch file scopes."
            }),
        ));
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

    Ok(scopes)
}
async fn augment_review(
    db: &mut PgConnection,
    project: &str,
    member: &Value,
    task: &Value,
    snapshot: &mut Value,
) -> Result<()> {
    let request: Value = sqlx::query_scalar(
        "SELECT details || jsonb_build_object('id',id,'revision',revision,'task_id',task_id,
                 'manifest_id',manifest_id,'gate',gate,'state',state) FROM checklist.review_requests
                 WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(id(&member["review_request_id"])?)
    .fetch_optional(&mut *db)
    .await?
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

    Ok(())
}
async fn rehearse(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &mut Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<()> {
    // Rehearse the whole normalized selection, including real reservations and
    // independence, under one rollback-only internal dispatch.
    let mut rehearsal = db.begin().await?;
    let rehearsed = async {
        persist(&mut rehearsal, batch).await?;
        dispatch(&mut rehearsal, prepared, batch, subject, files).await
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

    Ok(())
}
