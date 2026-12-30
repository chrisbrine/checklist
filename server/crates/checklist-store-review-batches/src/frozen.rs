macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }

mod creation;
pub(super) use creation::create;
mod dispatch;
use super::*;
use checklist_domain::authority::{Lane, Scopes};
use ring::digest::{SHA256, digest};

fn check_file_proof(
    proof: Option<&VerifiedFiles>,
    empty: bool,
    stage: &str,
    ok: impl FnOnce(&VerifiedFiles) -> bool,
) -> Result<()> {
    match proof {
        None if !empty => Err(Fault::code("FILE_ACCESS_REQUIRED")),
        Some(f) if !ok(f) => {
            let next = format!("Request a fresh proof matching the {stage} batch file scopes.");
            Err(Fault::Rule(
                "FILE_ACCESS_REQUIRED",
                json!({"reason":"file_scope_proof_invalid","next_step":next}),
            ))
        }
        _ => Ok(()),
    }
}

fn digest_value(batch: &Value) -> Result<String> {
    let mut v = batch.as_object().ok_or(Error::Conflict)?.clone();
    v.remove("digest");
    let bytes = serde_jcs::to_vec(&v).map_err(|_| Fault::Store(Error::Conflict))?;
    Ok(digest(&SHA256, &bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn verify_digest(batch: &Value) -> Result<()> {
    let calc = digest_value(batch)?;
    if batch["digest"].as_str() != Some(calc.as_str()) {
        let exp = json!({"batch_id":batch["id"],"sha256":batch["digest"]});
        return Err(Fault::stale_evidence(
            "digest_mismatch",
            exp,
            json!({"sha256":calc}),
            "Prepare a new batch from current tickets.",
        ));
    }
    Ok(())
}

async fn persist_members(db: &mut PgConnection, pid: &str, bid: &str, ms: &[Value]) -> Result<()> {
    if ms.is_empty() {
        return Ok(());
    }
    let ords: Vec<i32> = (0..ms.len() as i32).collect();
    let tids: Vec<&str> = ms
        .iter()
        .map(|m| id(&m["task_id"]))
        .collect::<Result<_>>()?;
    let revs: Vec<i64> = ms
        .iter()
        .map(|m| integer(&m["task_revision"]))
        .collect::<Result<_>>()?;
    let q = sqlx::query(include_str!("insert_members.sql"));
    binds!(q, pid, bid, &ords, &tids, &revs, ms)
        .execute(db)
        .await?;
    Ok(())
}

async fn persist(db: &mut PgConnection, batch: &Value) -> Result<()> {
    let mut det = batch.clone();
    let obj = det.as_object_mut().ok_or(Error::Conflict)?;
    obj.remove("members");
    obj.remove("digest");
    let (pid, bid, tid) = (
        id(&batch["project_id"])?,
        id(&batch["id"])?,
        id(&batch["triage_id"])?,
    );
    let (ph, dig) = (
        string(&batch["phase"], 20, false)?,
        string(&batch["digest"], 64, false)?,
    );
    let (pr, tr) = (
        integer(&batch["policy_revision"])?,
        integer(&batch["triage_revision"])?,
    );
    let q = sqlx::query(
        "INSERT INTO checklist.batches(project_id,id,revision,triage_id,phase,policy_revision,
         triage_revision,digest,created_at,details)
         VALUES ($1,$2,1,$3,$4,$5,$6,decode($7,'hex'),($8->>'created_at')::timestamptz,$8)",
    );
    binds!(q, pid, bid, tid, ph, pr, tr, dig, det)
        .execute(&mut *db)
        .await?;
    persist_members(
        db,
        pid,
        bid,
        batch["members"].as_array().ok_or(Error::Conflict)?,
    )
    .await
}

async fn check_policy_revision(
    db: &mut PgConnection,
    project: &str,
    batch: &Value,
    args: &Value,
) -> Result<()> {
    let bad_pol = |_| Fault::Rule("INVALID_INPUT", json!({"field":"policy_revision"}));
    let req_pol = integer(&args["policy_revision"]).map_err(bad_pol)?;
    let settings = checklist_store_projects::project(db, project).await?;
    if req_pol != integer(&batch["policy_revision"])?
        || settings["policy_revision"] != batch["policy_revision"]
    {
        return Err(Fault::code("POLICY_CHANGED"));
    }
    Ok(())
}

async fn check_claim_preconditions(
    db: &mut PgConnection,
    project: &str,
    batch: &Value,
    args: &Value,
) -> Result<()> {
    not_discarded(db, batch).await?;
    verify_digest(batch)?;
    let q = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM checklist.attempts WHERE project_id=$1 AND details->>'batch_id'=$2)",
    );
    if binds!(q, project, id(&batch["id"])?).fetch_one(&mut *db).await?
        || related(db, batch, "batch_claim").await?.is_some()
    {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    check_policy_revision(db, project, batch, args).await
}

pub(super) async fn claim(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    args: &Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<TransactionWork<Value>> {
    check_claim_preconditions(db, &prepared.project, batch, args).await?;
    let members = batch["members"].as_array().ok_or(Error::Conflict)?;
    let tids: Vec<&str> = members.iter().filter_map(|m| m["task_id"].as_str()).collect();
    let tasks = tickets::raw_many(db, &prepared.project, &tids).await?;
    let rev = batch["phase"] == "review";
    let rtargets = load_review_targets(db, &prepared.project, rev, members).await?;
    for m in members {
        let task = tasks.get(id(&m["task_id"])?).ok_or(Error::NotFound)?;
        checklist_store_review::helpers::verify_batch_claim_member(m, task, rev, &rtargets)?;
    }
    dispatch(db, prepared, batch, subject, files).await
}

type TargetMap = checklist_store_review::helpers::BatchTargetMap;

async fn load_review_targets(
    db: &mut PgConnection,
    p: &str,
    rev: bool,
    members: &[Value],
) -> Result<TargetMap> {
    let rids: Vec<&str> = if rev {
        members
            .iter()
            .filter_map(|m| m["review_request_id"].as_str())
            .collect()
    } else {
        return Ok(TargetMap::new());
    };
    if rids.is_empty() {
        return Ok(TargetMap::new());
    }
    type R = (String, String, String, String, i64, String, i64);
    let q = sqlx::query_as::<_, R>(include_str!("claim_review_targets.sql"));
    Ok(binds!(q, p, &rids)
        .fetch_all(db)
        .await?
        .into_iter()
        .map(|(q, t, m, g, qr, d, mr)| ((q, t, m, g), (qr, d, mr)))
        .collect())
}

async fn init_claim_receipt(
    db: &mut PgConnection,
    project: &str,
    batch: &Value,
    subject: &Subject<'_>,
    alloc: &Value,
) -> Result<(String, Value)> {
    let receipt = new_id();
    let who = actor(subject).principal;
    let disp = json!({"batch_id":batch["id"],"batch_digest":batch["digest"],"attempt_ids":alloc,"principal":who});
    let sql = "INSERT INTO checklist.workflow_records(id,project_id,family,revision,parent_id,actor,created_at,details) \
               VALUES ($1,$2,'batch_claim',1,$3,$4,statement_timestamp(),$5)";
    binds!(
        sqlx::query(sql),
        &receipt,
        project,
        id(&batch["id"])?,
        who,
        &disp
    )
    .execute(&mut *db)
    .await?;
    Ok((receipt, disp))
}

fn allocate_claim_ids(sel: &[Value]) -> Result<Value> {
    let mut alloc = json!({});
    for m in sel {
        alloc[id(&m["task_id"])?] = json!(new_id());
    }
    Ok(alloc)
}

async fn dispatch(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<TransactionWork<Value>> {
    let sel = batch["members"].as_array().ok_or(Error::Conflict)?;
    if !files.is_empty() && files.len() != sel.len() {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    let alloc = allocate_claim_ids(sel)?;
    let (receipt, mut disp) =
        init_claim_receipt(db, &prepared.project, batch, subject, &alloc).await?;
    let dispatcher = dispatch::Dispatch { prepared, batch, subject, allocated: &alloc };
    let (mut work, mut claims) = (TransactionWork::new(context(batch)), Vec::with_capacity(sel.len()));
    for (n, m) in sel.iter().enumerate() {
        let claimed = dispatcher.claim(db, n, m, files.get(n).copied().flatten()).await?;
        let (claim, attempt) = dispatcher.finish(db, m, claimed, &mut work).await?;
        disp["attempt_ids"][id(&m["task_id"])?] = json!(attempt);
        claims.push(claim);
    }
    let q = sqlx::query("UPDATE checklist.workflow_records SET details=$3 WHERE project_id=$1 AND id=$2");
    binds!(q, &prepared.project, &receipt, disp).execute(&mut *db).await?;
    let aids: Vec<_> = claims.iter().map(|c| c["id"].clone()).collect();
    (work.outcome["claim_id"], work.outcome["digest"]) = (json!(receipt), batch["digest"].clone());
    (work.outcome["claims"], work.outcome["triage_effect"]) =
        (json!(claims), json!("retained_by_batch_workflow"));
    let ev = json!({"batch_id": batch["id"], "claim_id": receipt, "attempt_ids": aids});
    event(&mut work, batch, subject, "batch_claimed", ev)?;
    Ok(work)
}

async fn insert_discard_disposition(
    db: &mut PgConnection,
    batch: &Value,
    reason: &str,
    subject: &Subject<'_>,
    work: &mut TransactionWork<Value>,
) -> Result<()> {
    let author = actor(subject);
    let did = new_id();
    let now: Value = sqlx::query_scalar("SELECT to_jsonb(statement_timestamp())")
        .fetch_one(&mut *db)
        .await?;
    let sid = if author.proof.is_some() { "human" } else { &author.issuer };
    let disp = json!({"id":did,"project_id":batch["project_id"],"batch_id":batch["id"],"batch_digest":batch["digest"],
        "triage_id":batch["triage_id"],"disposition":"discarded","actor":author.principal,"session_id":sid,"reason":reason,"created_at":now,"revision":1});
    let q = sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,parent_id,state,actor,created_at,details)
         VALUES ($1,$2,'batch_disposition',1,$3,'discarded',$4,statement_timestamp(),$5)",
    );
    let (pid, bid) = (id(&batch["project_id"])?, id(&batch["id"])?);
    binds!(q, did, pid, bid, &author.principal, &disp).execute(&mut *db).await?;
    event(work, batch, subject, "batch_discarded", disp)
}

pub(super) async fn discard(
    db: &mut PgConnection,
    _prepared: &Prepared,
    batch: &Value,
    args: &Value,
    subject: &Subject<'_>,
) -> Result<TransactionWork<Value>> {
    let reason = string(&args["reason"], 16000, false)?.trim();
    let q = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM checklist.workflow_records WHERE project_id=$1 AND family='batch_claim' AND parent_id=$2)
         OR EXISTS(SELECT 1 FROM checklist.attempts WHERE project_id=$1 AND details->>'batch_id'=$2)",
    );
    if binds!(q, id(&batch["project_id"])?, id(&batch["id"])?).fetch_one(&mut *db).await? {
        return Err(Fault::code("BATCH_ALREADY_CLAIMED"));
    }
    let mut work = TransactionWork::new(Value::Null);
    if related(db, batch, "batch_disposition").await?.is_none() {
        insert_discard_disposition(db, batch, reason, subject, &mut work).await?;
    }
    work.outcome = projection::project(db, batch).await?;
    Ok(work)
}
