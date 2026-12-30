use super::*;
pub(super) struct Selection<'a> {
    pub prepared: &'a Prepared,
    pub batch: &'a Value,
    pub args: &'a Value,
    pub phase: &'a str,
    pub release: bool,
}
#[derive(Default)]
struct Keys {
    tasks: BTreeSet<String>,
    attempts: BTreeSet<String>,
}
impl Selection<'_> {
    pub(super) async fn inputs(
        &self,
        db: &mut PgConnection,
        sel: &[Value],
    ) -> Result<(BTreeSet<String>, Vec<Value>)> {
        let ids: Vec<&str> = sel
            .iter()
            .filter_map(|m| m["attempt_id"].as_str())
            .collect();
        let rows: Vec<(String, Value)> = if ids.is_empty() {
            Vec::new()
        } else {
            let q = sqlx::query_as(include_str!("../load_attempts.sql"));
            q.bind(&self.prepared.project)
                .bind(&ids)
                .fetch_all(&mut *db)
                .await?
        };
        let attempts: std::collections::HashMap<String, Value> = rows.into_iter().collect();
        let (mut keys, mut inputs) = (Keys::default(), Vec::with_capacity(sel.len()));
        for m in sel {
            inputs.push(self.member(m, &attempts, &mut keys)?);
        }
        if !self.release && keys.tasks != active_tasks(db, self.batch).await? {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        Ok((keys.tasks, inputs))
    }
    fn verify_active_attempt<'a>(&self, m: &Value, att: &'a Value) -> Result<&'a str> {
        let matches = att["batch_id"] == self.batch["id"]
            && att["batch_digest"] == self.batch["digest"]
            && att["phase"] == self.phase
            && att["state"] == "active";
        if !matches {
            return Err(Fault::code("STALE_CLAIM"));
        }
        let task = id(&att["task_id"])?;
        if m.get("task_id").is_some_and(|s| s != task) {
            return Err(Fault::code("STALE_CLAIM"));
        }
        Ok(task)
    }

    fn member(
        &self,
        m: &Value,
        attempts: &std::collections::HashMap<String, Value>,
        keys: &mut Keys,
    ) -> Result<Value> {
        let aid = id(&m["attempt_id"])?;
        let att = attempts.get(aid).ok_or_else(|| Fault::code("STALE_CLAIM"))?;
        let task = self.verify_active_attempt(m, att)?;
        let duplicate_code = if self.release { "INVALID_INPUT" } else { "REVISION_CONFLICT" };
        if !keys.tasks.insert(task.to_owned()) || !keys.attempts.insert(aid.to_owned()) {
            return Err(Fault::code(duplicate_code));
        }
        if !self.prepared.tasks.iter().any(|t| t == task) {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        let mut inp = m.clone();
        inp.as_object_mut().ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        inp["task_id"] = json!(task);
        if self.release {
            attach_release_fields(&mut inp, self.args)?;
        }
        Ok(inp)
    }
}

fn attach_release_fields(inp: &mut Value, args: &Value) -> Result<()> {
    inp["reason"] = json!(string(&args["reason"], 16000, false)?.trim());
    if let Some(r) = args.get("final_report") {
        inp["final_report"] = r.clone();
    }
    Ok(())
}
pub(super) async fn apply_member(
    db: &mut PgConnection,
    p: &Prepared,
    action: &str,
    inp: &Value,
    ctx: WorkContext<'_>,
    release: bool,
) -> Result<TransactionWork<Value>> {
    let WorkContext { subject, store } = ctx;
    if release {
        let idx = p
            .tasks
            .iter()
            .position(|t| Some(t.as_str()) == inp["task_id"].as_str())
            .ok_or(Error::Conflict)?;
        return authority::apply(db, &p.authority[idx], action, inp, borrowed(subject), None)
            .await
            .map_err(fault);
    }
    let mctx = review::MemberContext {
        subject,
        store,
        archives: &p.archives,
    };
    review::apply_member_with_store(db, &p.project, action, inp, mctx).await
}
