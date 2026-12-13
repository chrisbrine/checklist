use super::{Error, PgConnection, SessionBinding, Uuid, Value, Workspace, json, set_fallback};

pub(super) async fn prepare_response(
    db: &mut PgConnection,
    (project, task): (&str, &str),
    attempt: Uuid,
    binding: SessionBinding<'_>,
    workspace: Option<&Workspace>,
    response: &mut Value,
) -> Result<&'static str, Error> {
    let membership = membership(db, (project, task), binding, &response["key"]).await?;
    let guidance = membership["text"].as_str().ok_or(Error::Conflict)?;
    let selectors = json!({"project_id":project,"task_id":task});
    let prompt = format!(
        "Use Checklist for this ticket. Read the exact ticket and its project rules. \
         Attach this verified conversation using session_attach_task with {selectors}. \
         Attaching grants no claim or assignment. Checklist native start reference: {attempt}\n{guidance}"
    );
    response["triage_membership"] = membership;
    set_fallback(response, "unavailable");
    response["fallback"]["instruction"] = json!(prompt);
    response["fallback"]["owner_step"] =
        json!("Open this ticket in Checklist, choose Use in Codex, and press Send.");
    if let Some(workspace) = workspace {
        response["state"] = json!("prepared");
        response["host_request"] =
            json!({"tool":"codex_app.create_thread","prompt":prompt,"workspace":workspace});
        response["limitation"] = json!(
            "The native broker resolves the workspace binding on its host and reports the actual result. Preparation launches nothing."
        );
        Ok("prepared")
    } else {
        Ok("unavailable")
    }
}

async fn membership(
    db: &mut PgConnection,
    (project, task): (&str, &str),
    actor: SessionBinding<'_>,
    key: &Value,
) -> Result<Value, Error> {
    let mut data: Value = sqlx::query_scalar(include_str!("dispatch.sql"))
        .bind(project)
        .bind(task)
        .bind(actor.session)
        .bind(actor.generation)
        .fetch_one(db)
        .await?;
    data["text"] = json!(guidance(&data, key.as_str().ok_or(Error::Conflict)?));
    if !data["caller_triage"].is_null() && data["caller_triage"]["triage_id"] != data["triage_id"] {
        let caller_triage = &data["caller_triage"];
        data["add_command"] = json!({"method":"group_membership","arguments":{
            "project_id":project,"group_id":caller_triage["triage_id"],"task_id":task,
            "action":"add","expected_revision":caller_triage["expected_revision"]}});
    }
    Ok(data)
}

fn guidance(data: &Value, key: &str) -> String {
    if data["state"] == "none" {
        return format!(
            "{key} is in no Triage. Ask the conversation that sent you this work to add it."
        );
    }
    let label = format!(
        "{} {}",
        data["key"].as_str().unwrap_or_default(),
        data["name"]
    );
    if data["plan"] == true {
        format!(
            "{key} is in plan {label} without an orchestrator. Your claim removes it from the plan. Ask the conversation that sent you this work to add it to its Triage. Do not call triage_orchestrate."
        )
    } else {
        format!(
            "Your claim keeps {key} in Triage {label}, held by conversation {}. Do not call triage_orchestrate.",
            data["orchestrator_session_id"]
        )
    }
}
