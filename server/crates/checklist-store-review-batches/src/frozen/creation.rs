use super::*;
use checklist_store_core::evidence_mismatch::{apply_review_snapshot, batch_member_keys_valid};
use std::collections::HashMap;

struct Selection<'a> {
    triage: &'a str,
    group: Value,
    phase: &'a str,
    selected: &'a [Value],
    ids: BTreeSet<String>,
}

struct Prefetched {
    tasks: HashMap<String, Value>,
    memberships: HashMap<String, Value>,
    requests: HashMap<String, Value>,
    manifests: HashMap<String, Value>,
}

pub(crate) async fn create(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<TransactionWork<Value>> {
    let project = &prepared.project;
    let sel = load_selection(db, project, args, files).await?;
    let settings = checklist_store_projects::project(db, project).await?;
    let prefetched =
        prefetch_members(db, project, sel.triage, sel.phase, sel.selected, &sel.ids).await?;
    let mut batch = build_batch(
        db,
        project,
        &sel,
        (&settings, &prefetched, args),
        (subject, files),
    )
    .await?;
    rehearse(db, prepared, &mut batch, subject, files).await?;
    batch["digest"] = json!(digest_value(&batch)?);
    persist(db, &batch).await?;
    let mut work = TransactionWork::new(projection::project(db, &batch).await?);
    let payload = json!({"batch_id":batch["id"],"digest":batch["digest"],"triage_revision":batch["triage_revision"],"task_ids":sel.ids});
    event(&mut work, &batch, subject, "batch_prepared", payload)?;
    Ok(work)
}

async fn build_batch(
    db: &mut PgConnection,
    project: &str,
    sel: &Selection<'_>,
    (settings, prefetched, args): (&Value, &Prefetched, &Value),
    (subject, files): (&Subject<'_>, &[Option<&VerifiedFiles>]),
) -> Result<Value> {
    let snap = Snapshot {
        phase: sel.phase,
        settings,
        prefetched,
    };
    let mut frozen = Vec::with_capacity(sel.selected.len());
    for (n, m) in sel.selected.iter().enumerate() {
        frozen.push(snap.member(m, files.get(n).copied().flatten())?);
    }
    let now: Value = sqlx::query_scalar("SELECT to_jsonb(statement_timestamp())")
        .fetch_one(&mut *db)
        .await?;
    let mut batch = json!({"id":new_id(),"project_id":project,"triage_id":sel.triage,
        "triage_key":sel.group["key"],"triage_name":sel.group["name"],"triage_revision":sel.group["revision"],
        "phase":sel.phase,"policy_revision":settings["policy_revision"],"policy_snapshot":settings["policy"],
        "members":frozen,"checks":args.get("checks").cloned().unwrap_or_else(|| json!([])),
        "revision":1,"prepared_by":actor(subject).principal,"created_at":now});
    batch["digest"] = json!(digest_value(&batch)?);
    Ok(batch)
}

async fn fetch_id_map(
    db: &mut PgConnection,
    sql: &'static str,
    project: &str,
    ids: &[&str],
) -> Result<HashMap<String, Value>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let q = sqlx::query_as::<_, (String, Value)>(sql);
    Ok(binds!(q, project, ids)
        .fetch_all(db)
        .await?
        .into_iter()
        .collect())
}

async fn prefetch_members(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
    phase: &str,
    selected: &[Value],
    ids: &BTreeSet<String>,
) -> Result<Prefetched> {
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let tasks = tickets::raw_many(db, project, &id_refs).await?;
    let q = sqlx::query_as::<_, (String, Value)>(include_str!("../prefetch_memberships.sql"));
    let memberships = binds!(q, project, triage, &id_refs)
        .fetch_all(&mut *db)
        .await?
        .into_iter()
        .collect();
    let (mut requests, mut manifests) = (HashMap::new(), HashMap::new());
    if phase == "review" {
        let rids: Vec<&str> = selected
            .iter()
            .filter_map(|m| m["review_request_id"].as_str())
            .collect();
        let mids: Vec<&str> = selected
            .iter()
            .filter_map(|m| m["target_manifest_id"].as_str())
            .collect();
        requests =
            fetch_id_map(db, include_str!("../prefetch_requests.sql"), project, &rids).await?;
        manifests = fetch_id_map(
            db,
            include_str!("../prefetch_manifests.sql"),
            project,
            &mids,
        )
        .await?;
    }
    Ok(Prefetched {
        tasks,
        memberships,
        requests,
        manifests,
    })
}

async fn load_triage_and_phase<'a>(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
    args: &'a Value,
) -> Result<(Value, &'a str)> {
    let q = sqlx::query_scalar::<_, Value>(
        "SELECT details || jsonb_build_object('id',id,'key',key,'name',name,'revision',revision,'archived',archived)
         FROM checklist.triages WHERE project_id=$1 AND id=$2",
    );
    let group = binds!(q, project, triage)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))?;
    revision(args, integer(&group["revision"])?)?;
    let phase = string(&args["phase"], 20, false)?;
    if group["archived"] == true || !matches!(phase, "implementation" | "review") {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok((group, phase))
}

async fn load_selection<'a>(
    db: &mut PgConnection,
    project: &str,
    args: &'a Value,
    files: &[Option<&VerifiedFiles>],
) -> Result<Selection<'a>> {
    let triage = id(&args["triage_id"])?;
    let (group, phase) = load_triage_and_phase(db, project, triage, args).await?;
    let selected = members(&args["tasks"])?;
    let ids = unique_tasks(selected, "task_id")?;
    let q = sqlx::query_scalar::<_, String>(
        "SELECT task_id::text FROM checklist.triage_memberships
         WHERE project_id=$1 AND triage_id=$2 AND exited_at IS NULL",
    );
    let current: BTreeSet<String> = binds!(q, project, triage)
        .fetch_all(&mut *db)
        .await?
        .into_iter()
        .collect();
    if !ids.is_subset(&current) {
        return Err(Fault::code("REVISION_CONFLICT"));
    }
    if args.get("checks").is_some_and(|c| !c.is_array())
        || (!files.is_empty() && files.len() != selected.len())
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(Selection { triage, group, phase, selected, ids })
}

struct Snapshot<'a> {
    phase: &'a str,
    settings: &'a Value,
    prefetched: &'a Prefetched,
}

impl Snapshot<'_> {
    fn member(&self, m: &Value, proof: Option<&VerifiedFiles>) -> Result<Value> {
        if !batch_member_keys_valid(m, self.phase) {
            return Err(Fault::code("INVALID_INPUT"));
        }
        integer(&m["expected_revision"])?;
        let tid = id(&m["task_id"])?;
        let task = self.prefetched.tasks.get(tid).ok_or(Error::NotFound)?;
        revision(m, integer(&task["revision"])?)?;
        if m.get("key").is_some_and(|k| k != &task["key"]) {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let scopes = member_scopes(m, proof)?;
        let mem = self
            .prefetched
            .memberships
            .get(tid)
            .ok_or(Error::NotFound)?;
        let mut snap = json!({"task_id":task["id"],"key":task["key"],"title":task["title"],
            "task_revision":task["revision"],"acceptance_revision":task.get("acceptance_revision").unwrap_or(&json!(1)),
            "membership":mem,"file_scopes":scopes.files,"lane_scopes":scopes.lanes,
            "policy_revision":self.settings["policy_revision"],"policy_snapshot":self.settings["policy"]});
        if self.phase == "review" {
            self.apply_review(m, task, &mut snap)?;
        }
        Ok(snap)
    }

    fn apply_review(&self, m: &Value, task: &Value, snap: &mut Value) -> Result<()> {
        let req = self.prefetched.requests.get(id(&m["review_request_id"])?);
        let man = self.prefetched.manifests.get(id(&m["target_manifest_id"])?);
        let (req, man) = req.zip(man).ok_or_else(|| Fault::code("NOT_FOUND"))?;
        let gate = string(&m["gate"], 200, false)?;
        if !apply_review_snapshot(req, man, task, gate, snap) {
            return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
        }
        Ok(())
    }
}

fn member_scopes(member: &Value, proof: Option<&VerifiedFiles>) -> Result<Scopes> {
    let empty = json!([]);
    let files = member
        .get("file_scopes")
        .unwrap_or(&empty)
        .as_array()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    check_file_proof(proof, files.is_empty(), "requested", |p| {
        p.files().len() == files.len()
    })?;
    let raw_lanes = member.get("lane_scopes").unwrap_or(&empty).clone();
    let lanes: Vec<Lane> =
        serde_json::from_value(raw_lanes).map_err(|_| Fault::code("INVALID_INPUT"))?;
    let scopes = Scopes {
        files: proof.map_or_else(Vec::new, |p| p.files().to_vec()),
        lanes,
    };
    scopes.validate().map_err(Fault::code)?;
    Ok(scopes)
}

async fn rehearse(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &mut Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<()> {
    let mut rehearsal = db.begin().await?;
    let rehearsed = async {
        persist(&mut rehearsal, batch).await?;
        dispatch(&mut rehearsal, prepared, batch, subject, files).await
    }
    .await;
    rehearsal.rollback().await?;
    let claims = rehearsed?.outcome["claims"]
        .as_array()
        .ok_or(Error::Conflict)?
        .clone();
    for (n, claim) in claims.iter().enumerate() {
        copy_policy_fields(&mut batch["members"][n], claim);
    }
    Ok(())
}

fn copy_policy_fields(member: &mut Value, claim: &Value) {
    for field in ["policy_revision", "policy_snapshot"] {
        if let Some(v) = claim.get(field) {
            member[field] = v.clone();
        }
    }
}
