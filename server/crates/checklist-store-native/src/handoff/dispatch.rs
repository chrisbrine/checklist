use super::{Error, PgConnection, SessionBinding, Uuid, Value, Workspace, json, set_fallback};

/// The Rust-backed Mac app shows Codex continuation only for a recorded non-start.
const DRAFT_STEPS: &str = "open this ticket in Checklist. Under Codex continuation, choose \
    Prepare Codex draft, then Open Codex draft (or Copy instruction), and press Send in Codex \
    (an unsent composer draft is not a running session).";

pub(super) async fn prepare_response(
    db: &mut PgConnection,
    (project, task): (&str, &str),
    attempt: Uuid,
    binding: SessionBinding<'_>,
    workspace: Option<&Workspace>,
    response: &mut Value,
) -> Result<&'static str, Error> {
    let key = response["key"].as_str().ok_or(Error::Conflict)?.to_owned();
    let membership = membership(db, (project, task), binding, &key).await?;
    let selectors = json!({"project_id":project,"task_id":task});
    let prompt = format!(
        "Use Checklist for this ticket. Read the exact ticket (task_context) and its project rules \
         for this exact project_id. Attach this verified conversation using session_attach_task \
         with {selectors} (omit command_id on a fresh MCP write so the broker obtains a \
         server-issued ID; if a reply is lost, check command_status and reuse the original \
         command_id only with identical arguments). Attaching links context only and creates no \
         project, binds no folder (project_workspace_bind is separate), and grants no claim \
         (work_claim) or assignment. Checklist native start reference: {attempt}\n{}",
        membership["recipient_text"]
            .as_str()
            .ok_or(Error::Conflict)?
    );
    if let Some(notice) = membership.get("notice") {
        response["_checklist"] = json!({"notices":[notice]});
    }
    response["triage_membership"] = membership;
    set_fallback(response, "unavailable");
    response["fallback"]["instruction"] = json!(prompt);
    let Some(workspace) = workspace else {
        response["fallback"]["owner_step"] =
            json!(format!("Codex did not start. To continue, {DRAFT_STEPS}"));
        return Ok("unavailable");
    };
    response["fallback"]["owner_step"] = json!(format!(
        "Codex continuation appears only after the native broker reports that Codex did not \
         start this conversation (unavailable, refused or failed). Then {DRAFT_STEPS}"
    ));
    response["state"] = json!("prepared");
    response["host_request"] =
        json!({"tool":"codex_app.create_thread","prompt":prompt,"workspace":workspace});
    response["limitation"] = json!(
        "The native broker resolves the workspace binding on its host and reports the actual result. Preparation launches nothing."
    );
    Ok("prepared")
}

async fn membership(
    db: &mut PgConnection,
    (project, task): (&str, &str),
    actor: SessionBinding<'_>,
    key: &str,
) -> Result<Value, Error> {
    let mut data: Value = sqlx::query_scalar(include_str!("dispatch.sql"))
        .bind(project)
        .bind(task)
        .bind(actor.session)
        .bind(actor.generation)
        .fetch_one(db)
        .await?;
    data["recipient_text"] = json!(recipient_text(&data, key));
    let caller = data["caller_triage"].clone();
    let text = if caller.is_null() {
        free_caller(&mut data, (project, task), key)
    } else if caller["orchestration_connection"] == "recovery_required" {
        recovering_caller(&mut data, (project, task), key, &caller)
    } else {
        let revision = caller["expected_revision"].clone();
        own_caller(&mut data, (project, task), key, &revision)
    };
    data["text"] = json!(text);
    Ok(data)
}

/// Guidance for a dispatcher that orchestrates a Triage; `revision` fills its `add_command`.
fn own_caller(
    data: &mut Value,
    (project, task): (&str, &str),
    key: &str,
    revision: &Value,
) -> String {
    let caller = data["caller_triage"].clone();
    if caller["triage_id"] == data["triage_id"] {
        return format!("{key} is in your Triage {}.", label(&caller));
    }
    data["add_command"] = add_command(project, task, &caller["triage_id"], revision);
    if data["state"] == "none" {
        format!("{key} is in no Triage.")
    } else {
        format!(
            "{key} is in Triage {}, not in your Triage {}.",
            label(data),
            label(&caller)
        )
    }
}

/// Guidance for a re-enrolled dispatcher whose Triage needs resume: never start a second one.
fn recovering_caller(
    data: &mut Value,
    (project, task): (&str, &str),
    key: &str,
    caller: &Value,
) -> String {
    let revision = json!("<revision from resume_command>");
    let membership = own_caller(data, (project, task), key, &revision);
    data["resume_command"] = json!({"method":"triage_orchestrate","arguments":{
        "project_id":project,"triage_id":caller["triage_id"],
        "expected_revision":caller["expected_revision"],"action":"resume",
        "reason":"Resume the same verified native conversation"}});
    let text = format!(
        "{membership} Your Triage {} needs recovery after re-enrollment: call triage_orchestrate \
         action=resume with resume_command before you dispatch. Do not start a second Triage.",
        label(caller)
    );
    data["notice"] = json!(text);
    text
}

/// Guidance for a dispatcher that orchestrates no Triage in this project.
fn free_caller(data: &mut Value, (project, task): (&str, &str), key: &str) -> String {
    if data["state"] == "none" {
        let text = format!(
            "{key} is in no Triage, so only the recipient will get its notes. If you orchestrate \
             this work, call triage_orchestrate action=start without triage_id, then use \
             add_command before the recipient claims."
        );
        data["start_command"] = json!({"method":"triage_orchestrate",
            "arguments":{"project_id":project,"action":"start"}});
        data["add_command"] = add_command(
            project,
            task,
            &json!("<triage_id from start_command>"),
            &json!("<revision from start_command>"),
        );
        data["notice"] = json!(text);
        return text;
    }
    if data["plan"] == true {
        format!(
            "{key} is in Triage {}, a plan with no orchestrator; the recipient's claim removes it from that plan.",
            label(data)
        )
    } else {
        format!(
            "{key} stays in {}, which another conversation orchestrates. The recipient's claim keeps it there.",
            label(data)
        )
    }
}

/// The line for the receiving conversation, appended to its prompt and instruction.
fn recipient_text(data: &Value, key: &str) -> String {
    if data["state"] == "none" {
        return format!(
            "{key} is in no Triage; ask the conversation that sent you this work to add it."
        );
    }
    if data["plan"] == true {
        format!(
            "{key} is in Triage {}, a plan with no orchestrator; your claim removes it from that plan. \
             Ask the conversation that sent you this work to add it to its Triage. Do not call triage_orchestrate.",
            label(data)
        )
    } else {
        format!(
            "Your claim keeps {key} in Triage {}, which conversation {} holds. Do not call triage_orchestrate.",
            label(data),
            data["orchestrator_session_id"]
        )
    }
}

fn label(triage: &Value) -> String {
    format!(
        "{} {}",
        triage["key"].as_str().unwrap_or_default(),
        triage["name"]
    )
}

/// The caller supplies no command_id; the broker obtains a new admission.
fn add_command(project: &str, task: &str, triage: &Value, revision: &Value) -> Value {
    json!({"method":"group_membership","arguments":{"project_id":project,"group_id":triage,
        "task_id":task,"action":"add","expected_revision":revision}})
}
