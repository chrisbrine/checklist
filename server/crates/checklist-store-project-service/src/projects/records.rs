mod agent;
mod context;
mod edit;
mod icon;
mod settings;
use super::*;
use agent::create_by_agent;
use checklist_domain::identity::{BROWSER_PROJECT_LIMIT, BrowserCapability};
pub(super) use edit::edit;
pub(super) use icon::save_icon;
pub use icon::{ProjectIcon, icon_upload};
pub(super) use settings::{save_settings, validate_settings};

/// Who receives the creator grant of a new project.
#[derive(Clone, Copy)]
enum Creator {
    /// The owner device or setup machine that issued the command.
    Issuer,
    /// An agent session: its access comes from its machine's grants, and the
    /// owner gets the grant that an owner-created project gives the owner.
    AgentSession,
}

pub async fn create(
    db: &mut PgConnection,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    create_project(db, args, effects, Creator::Issuer).await
}

/// `project_create`: the owner names no project, and an agent session is
/// admitted under its own project grant. No other caller creates here.
pub(super) async fn create_command(
    db: &mut PgConnection,
    pid: Option<&str>,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    match (effects.actor.proof.is_some(), pid) {
        (true, None) => create(db, args, effects).await,
        (false, Some(_)) => create_by_agent(db, args, effects).await,
        _ => Err(Fault::code("FORBIDDEN")),
    }
}

/// The validated name, key prefix, details and policy of a `project_create`.
/// Only the owner sets a root, so `root_path` is refused here.
fn create_fields(args: &Value) -> Result<(&str, String, (Value, Value)), Fault> {
    let name = string(&args["name"], 200, false)?;
    let prefix = key_prefix(args["key_prefix"].as_str().unwrap_or("TASK"))
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if args.get("root_path").is_some() {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    Ok((name, prefix, project_defaults(args)?))
}

async fn create_project(
    db: &mut PgConnection,
    args: &Value,
    effects: &mut Effects<'_>,
    creator: Creator,
) -> CommandResult {
    let (name, prefix, (details, policy)) = create_fields(args)?;
    let id = new_id();
    insert_project(db, &id, (name, &prefix), details, (effects.actor, creator)).await?;
    for (order, (name, category, color)) in DEFAULT_STATUSES.into_iter().enumerate() {
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,color,sort_order)
            VALUES ($1,$2,1,$3,$4,$5,$6)",
        )
        .bind(&id)
        .bind(new_id())
        .bind(name)
        .bind(category)
        .bind(color)
        .bind(order as i64)
        .execute(&mut *db)
        .await?;
    }
    sqlx::query("INSERT INTO checklist.project_revisions(project_id,id,family,revision,version,created_at,details)
        VALUES ($1,$2,'policy_revision',1,1,statement_timestamp(),$3)")
        .bind(&id).bind(new_id()).bind(json!({"policy":policy})).execute(&mut *db).await?;
    effects.events.push(effects.actor.event(
        &id,
        (&id, "project"),
        "project_created",
        1,
        json!({"name":name,"origin":effects.actor.origin()}),
    ));
    Ok(project(db, &id).await?)
}

async fn insert_project(
    db: &mut PgConnection,
    id: &str,
    (name, prefix): (&str, &str),
    details: Value,
    (actor, creator): (&Actor, Creator),
) -> Result<(), Fault> {
    sqlx::query("SELECT checklist.lock_container_project_grants()")
        .execute(&mut *db)
        .await?;
    sqlx::query("INSERT INTO checklist.projects
        (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,context_revision,
         closed_days,next_ticket_number,next_epic_number,next_triage_number,created_at,updated_at,details)
        VALUES ($1,1,$2,$3,'allowed',1,1,1,1,30,1,1,1,statement_timestamp(),statement_timestamp(),$4)")
        .bind(id).bind(name).bind(prefix).bind(details).execute(&mut *db).await?;
    for query in [
        "INSERT INTO checklist.project_work_fences VALUES ($1)",
        "INSERT INTO checklist.project_removal_fences(project_id) VALUES ($1)",
    ] {
        sqlx::query(query).bind(id).execute(&mut *db).await?;
    }
    grant_creator(db, id, actor, creator).await?;
    grant_browser_readers(db, id).await?;
    sqlx::query("SELECT checklist.add_all_project_machine_grants(NULL,$1,false)")
        .bind(id)
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT checklist.add_container_session_projects(NULL,$1,NULL,false)")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

async fn grant_creator(
    db: &mut PgConnection,
    id: &str,
    actor: &Actor,
    creator: Creator,
) -> Result<(), Error> {
    let query = match creator {
        Creator::Issuer => sqlx::query(
            "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
            SELECT $1,$2,$3,'{}'
            WHERE NOT EXISTS (SELECT FROM checklist.identity_machines WHERE issuer_id=$2 AND all_projects)",
        )
        .bind(id)
        .bind(&actor.issuer)
        .bind(actor.generation),
        // The installation's one owner principal sees every project it did not create too.
        Creator::AgentSession => sqlx::query(
            "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
            SELECT $1,i.id,1,'{}' FROM checklist.issuer_bindings i
            JOIN checklist.identity_owner_state s ON s.principal=i.principal AND s.initialized
            WHERE i.kind='owner_device' AND i.revoked_at IS NULL",
        )
        .bind(id),
    };
    query.execute(db).await?;
    Ok(())
}

/// Checklist web sees every project the Mac app sees (owner direction, 13
/// December 2026): each live browser reader gets every browser capability, up
/// to the web's live-project bound so another project never breaks the reader.
/// insert_project holds the project creation lock, which pairing also takes.
async fn grant_browser_readers(db: &mut PgConnection, id: &str) -> Result<(), Error> {
    let capabilities = serde_json::to_value(BrowserCapability::ALL).map_err(|_| Error::Conflict)?;
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
        SELECT $1,r.issuer_id,1,NULL,$2 FROM checklist.identity_browser_readers r
        JOIN checklist.issuer_bindings i ON i.id=r.issuer_id AND i.revoked_at IS NULL
        WHERE (SELECT count(*) FROM checklist.project_grants g JOIN checklist.projects p ON p.id=g.project_id
               WHERE g.issuer_id=r.issuer_id AND g.revoked_at IS NULL AND NOT p.archived) < $3
        ON CONFLICT (project_id,issuer_id) DO NOTHING",
    )
    .bind(id)
    .bind(capabilities)
    .bind(BROWSER_PROJECT_LIMIT as i64)
    .execute(db)
    .await?;
    Ok(())
}

async fn require_no_active_work(db: &mut PgConnection, pid: &str) -> Result<(), Fault> {
    let (claimed, checked, asked): (Vec<String>, Vec<String>, Vec<String>) = sqlx::query_as(
        "SELECT
           ARRAY(SELECT DISTINCT COALESCE(t.key,'a ticket') FROM checklist.attempts a
             LEFT JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id
             WHERE a.project_id=$1 AND a.state='active' ORDER BY 1),
           ARRAY(SELECT key FROM checklist.tickets WHERE project_id=$1
             AND details ? 'active_verification_request_id' ORDER BY key),
           ARRAY(SELECT DISTINCT COALESCE(t.key,'a ticket') FROM checklist.human_requests r
             LEFT JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.task_id
             WHERE r.project_id=$1 AND r.state IN ('pending','open') ORDER BY 1)",
    )
    .bind(pid)
    .fetch_one(db)
    .await?;
    if claimed.is_empty() && checked.is_empty() && asked.is_empty() {
        return Ok(());
    }
    Err(Fault::Rule(
        "CLAIM_CONFLICT",
        json!({
            "active_attempt_task_keys":claimed,
            "active_check_task_keys":checked,
            "pending_request_task_keys":asked,
        }),
    ))
}

fn validate_capture_defaults(defaults: &Value) -> Result<(), Fault> {
    const KINDS: &[&str] = &["work", "bug", "asset", "playtest", "question"];
    let fields = defaults
        .as_object()
        .filter(|fields| fields.len() == 3)
        .ok_or(Error::InvalidInput)?;
    let kinds = fields
        .get("enabled_kinds")
        .and_then(Value::as_array)
        .ok_or(Error::InvalidInput)?;
    let default = fields
        .get("default_kind")
        .and_then(Value::as_str)
        .ok_or(Error::InvalidInput)?;
    let members = kinds
        .iter()
        .filter_map(Value::as_str)
        .collect::<std::collections::HashSet<_>>();
    if kinds.len() != members.len()
        || !members.contains("work")
        || !members.contains(default)
        || members.iter().any(|kind| !KINDS.contains(kind))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let hints = fields
        .get("starter_overrides")
        .and_then(Value::as_array)
        .filter(|hints| hints.len() <= 5)
        .ok_or(Error::InvalidInput)?;
    let mut seen = std::collections::HashSet::new();
    for hint in hints {
        let kind = hint["kind"].as_str().ok_or(Error::InvalidInput)?;
        if !KINDS.contains(&kind)
            || !seen.insert(kind)
            || hint.as_object().is_none_or(|o| {
                o.len() < 2
                    || o.keys()
                        .any(|k| !matches!(k.as_str(), "kind" | "brief_hint" | "outcome_hint"))
            })
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        for key in ["brief_hint", "outcome_hint"] {
            if let Some(hint) = hint.get(key) {
                string(hint, 400, false)?;
            }
        }
    }
    Ok(())
}

fn project_defaults(args: &Value) -> Result<(Value, Value), Fault> {
    let mut details = json!({
        "icon":"checklist","accent":"blue",
        "capture_defaults":{"enabled_kinds":["work","bug","asset","playtest","question"],"default_kind":"work","starter_overrides":[]},
        "default_view":{"group_by":"status","order_by":"manual"},"alert_override":"inherit",
    });
    for field in ["icon", "accent"] {
        if let Some(value) = args.get(field) {
            string(value, 100, false)?;
            details[field] = value.clone();
        }
    }
    let providers = ["codex", "claude"];
    let role = json!({"providers":providers,"preferred_provider":"codex","preferred_models":[]});
    let policy = json!({"routing_preset":"shared","allowed_providers":providers,
        "roles":{"coordinator":role,"implementer":role,"reviewer":role},"required_gates":["review"],
        "review_batch_policy":"complete_passing_independently","task_kind_overrides":[],
        "allow_human_decision_evidence":false,"agent_rule_changes":"allowed",
        "release_set_holds":false,"review_requirements":{}});
    details["policy"] = policy.clone();
    Ok((details, policy))
}
