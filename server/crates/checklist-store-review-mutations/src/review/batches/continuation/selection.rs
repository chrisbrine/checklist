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
        selected: &[Value],
    ) -> Result<(BTreeSet<String>, Vec<Value>)> {
        let mut keys = Keys::default();
        let mut inputs = Vec::with_capacity(selected.len());
        for member in selected {
            inputs.push(self.member(db, member, &mut keys).await?);
        }
        if !self.release && keys.tasks != active_tasks(db, self.batch).await? {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        Ok((keys.tasks, inputs))
    }
    async fn member(
        &self,
        db: &mut PgConnection,
        member: &Value,
        keys: &mut Keys,
    ) -> Result<Value> {
        let (prepared, batch, args, phase, release) = (
            self.prepared,
            self.batch,
            self.args,
            self.phase,
            self.release,
        );
        let attempt_id = id(&member["attempt_id"])?;
        let attempt: Value = sqlx::query_scalar(
            "SELECT details || jsonb_build_object('task_id',task_id,'phase',phase,'state',state)
             FROM checklist.attempts WHERE project_id=$1 AND id=$2",
        )
        .bind(&prepared.project)
        .bind(attempt_id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(|| Fault::code("STALE_CLAIM"))?;
        if attempt["batch_id"] != batch["id"]
            || attempt["batch_digest"] != batch["digest"]
            || attempt["phase"] != phase
            || attempt["state"] != "active"
        {
            return Err(Fault::code("STALE_CLAIM"));
        }
        let task = id(&attempt["task_id"])?;
        if member
            .get("task_id")
            .is_some_and(|supplied| supplied != task)
        {
            return Err(Fault::code("STALE_CLAIM"));
        }
        if !keys.tasks.insert(task.to_owned()) || !keys.attempts.insert(attempt_id.to_owned()) {
            return Err(Fault::code(if release {
                "INVALID_INPUT"
            } else {
                "REVISION_CONFLICT"
            }));
        }
        if !prepared.tasks.iter().any(|prepared| prepared == task) {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        let mut input = member.clone();
        input
            .as_object_mut()
            .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        input["task_id"] = json!(task);
        if release {
            input["reason"] = json!(string(&args["reason"], 16000, false)?.trim());
            if let Some(report) = args.get("final_report") {
                input["final_report"] = report.clone();
            }
        }

        Ok(input)
    }
}
pub(super) async fn apply_member(
    db: &mut PgConnection,
    prepared: &Prepared,
    action: &str,
    input: &Value,
    context: WorkContext<'_>,
    release: bool,
) -> Result<TransactionWork<Value>> {
    let WorkContext { subject, store } = context;
    let result = if release {
        let index = prepared
            .tasks
            .iter()
            .position(|task| Some(task.as_str()) == input["task_id"].as_str())
            .ok_or(Error::Conflict)?;
        authority::apply(
            db,
            &prepared.authority[index],
            action,
            input,
            borrowed(subject),
            None,
        )
        .await
        .map_err(fault)?
    } else {
        crate::review::apply_member_with_store(
            db,
            &prepared.project,
            action,
            input,
            crate::review::MemberContext {
                subject,
                store,
                archives: &prepared.archives,
            },
        )
        .await?
    };

    Ok(result)
}
