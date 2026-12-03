//! Transactional project records and the shared work fence.

pub(crate) mod epics;
pub(crate) mod taxonomy;

use crate::{
    Error,
    admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork},
    events::EventDraft,
    identity::AuthError,
    tickets,
};
use checklist_domain::{
    identity::{Digest, InvalidIdentity, Origin, identifier_valid},
    projects::{DEFAULT_STATUSES, key_prefix},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

macro_rules! sql_project {
    () => {
        "SELECT details || jsonb_strip_nulls(jsonb_build_object(
    'id',id,'project_id',id,'name',name,'key_prefix',key_prefix,'revision',revision,
    'archived',archived,'policy_revision',policy_revision,'settings_revision',settings_revision,
    'context_revision',context_revision,'taxonomy_revision',taxonomy_revision,
    'next_number',next_ticket_number,'next_epic_number',next_epic_number,
    'next_triage_number',next_triage_number,'created_at',created_at,'updated_at',updated_at,
    'policy',COALESCE(details->'policy','{}'::jsonb) ||
        jsonb_build_object('agent_rule_changes',agent_rule_changes)))
    FROM checklist.projects"
    };
}

#[derive(Clone, Copy)]
pub enum Read<'a> {
    Projects,
    Resolve,
    Taxonomy(&'a str),
    Policy(&'a str),
    Epics(&'a str),
    Triages(&'a str),
    Tickets(Option<&'a str>),
    Ticket(&'a str, &'a str),
    Relations(&'a str, Option<&'a str>),
}

impl<'a> Read<'a> {
    pub fn project(self) -> Option<&'a str> {
        match self {
            Self::Projects | Self::Resolve => None,
            Self::Tickets(project) => project,
            Self::Taxonomy(p)
            | Self::Policy(p)
            | Self::Epics(p)
            | Self::Triages(p)
            | Self::Ticket(p, _)
            | Self::Relations(p, _) => Some(p),
        }
    }

    pub fn method(self) -> &'static str {
        match self {
            Self::Projects => "project_list",
            Self::Resolve => "project_resolve",
            Self::Taxonomy(_) => "taxonomy_get",
            Self::Policy(_) => "policy_get",
            Self::Epics(_) => "epic_list",
            Self::Triages(_) => "triage_list",
            Self::Tickets(_) => "task_list",
            Self::Ticket(_, _) => "task_get",
            Self::Relations(_, _) => "relation_list",
        }
    }
}

pub struct ResourceView {
    pub data: Value,
    pub etag: String,
}

#[derive(Debug)]
pub enum ReadError {
    Auth(AuthError),
    Rule(&'static str, Value),
}

impl From<AuthError> for ReadError {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

impl From<Error> for ReadError {
    fn from(error: Error) -> Self {
        Self::Auth(error.into())
    }
}

impl From<sqlx::Error> for ReadError {
    fn from(error: sqlx::Error) -> Self {
        Error::from(error).into()
    }
}

impl From<Fault> for ReadError {
    fn from(error: Fault) -> Self {
        match error {
            Fault::Store(error) => error.into(),
            Fault::Rule(code, details) => Self::Rule(code, details),
        }
    }
}

pub(crate) struct ReadState<'a> {
    pub owner: bool,
    pub grants: &'a [(String, i64)],
    pub binding: Value,
    pub key: &'a [u8],
}

#[derive(Clone)]
pub(crate) struct Actor {
    pub principal: String,
    pub issuer: String,
    pub generation: i64,
    pub key_version: i32,
    pub proof: Option<Uuid>,
    pub command_id: String,
}

impl Actor {
    pub fn origin(&self) -> &'static str {
        if self.proof.is_some() {
            "human_ui"
        } else {
            "agent"
        }
    }

    pub async fn display(&self, db: &mut PgConnection, project: &str) -> Result<String, Error> {
        if self.proof.is_some() {
            return Ok("You".into());
        }
        let label: Option<String> = sqlx::query_scalar(
            "SELECT COALESCE(s.details->>'label','Worker')
             FROM checklist.sessions s JOIN checklist.session_projects p ON p.session_id=s.id
             WHERE s.id=$1 AND p.project_id=$2",
        )
        .bind(&self.issuer)
        .bind(project)
        .fetch_optional(db)
        .await?;
        Ok(label.unwrap_or_else(|| "Worker".into()))
    }

    pub fn event(
        &self,
        project: &str,
        entity: &str,
        family: &str,
        kind: &str,
        rev: i64,
        data: Value,
    ) -> EventDraft {
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(project.to_owned()),
            entity_id: Some(entity.to_owned()),
            actor: self.principal.clone(),
            kind: kind.to_owned(),
            entity_kind: Some(family.to_owned()),
            entity_revision: Some(rev),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: self.proof,
            payload: data,
        }
    }
}

#[derive(Debug)]
pub(crate) enum Fault {
    Store(Error),
    Rule(&'static str, Value),
}

impl Fault {
    pub fn code(code: &'static str) -> Self {
        Self::Rule(code, json!({}))
    }
}

impl From<Error> for Fault {
    fn from(value: Error) -> Self {
        match value {
            Error::NotFound => Self::code("NOT_FOUND"),
            Error::InvalidInput => Self::code("INVALID_INPUT"),
            error => Self::Store(error),
        }
    }
}

impl From<sqlx::Error> for Fault {
    fn from(value: sqlx::Error) -> Self {
        Self::Store(value.into())
    }
}

impl From<InvalidIdentity> for Fault {
    fn from(error: InvalidIdentity) -> Self {
        Error::from(error).into()
    }
}

pub(crate) type CommandResult = Result<Value, Fault>;

pub(crate) fn id(value: &Value) -> Result<&str, Fault> {
    value
        .as_str()
        .filter(|value| identifier_valid(value))
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

pub(crate) fn string(value: &Value, limit: usize, allow_empty: bool) -> Result<&str, Fault> {
    value
        .as_str()
        .filter(|value| {
            value.len() <= limit
                && !value.contains('\0')
                && (allow_empty || !value.trim().is_empty())
        })
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

pub(crate) fn revision(args: &Value, current: i64) -> Result<(), Fault> {
    match args.get("expected_revision").and_then(Value::as_i64) {
        Some(expected) if expected > 0 && expected == current => Ok(()),
        Some(_) => Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision":current}),
        )),
        None => Err(Fault::code("REVISION_REQUIRED")),
    }
}

pub(crate) fn new_id() -> String {
    Uuid::new_v4().to_string()
}

pub(crate) async fn project(db: &mut PgConnection, pid: &str) -> Result<Value, Error> {
    sqlx::query_scalar(concat!(sql_project!(), " WHERE id=$1"))
        .bind(pid)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

pub(crate) async fn project_list(
    db: &mut PgConnection,
    state: &ReadState<'_>,
) -> Result<Vec<Value>, Error> {
    let ids = state
        .grants
        .iter()
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    Ok(sqlx::query_scalar(concat!(
        sql_project!(),
        " WHERE id=ANY($1::text[]) ORDER BY storage_order LIMIT 10001"
    ))
    .bind(&ids)
    .fetch_all(db)
    .await?)
}

pub(crate) async fn read(
    db: &mut PgConnection,
    read: Read<'_>,
    args: &Value,
    state: &ReadState<'_>,
) -> CommandResult {
    match read {
        Read::Projects => {
            let mut rows = project_list(db, state).await?;
            if args["include_archived"] != true {
                rows.retain(|row| row["archived"] != true);
            }
            Ok(json!({"projects":rows}))
        }
        Read::Resolve => {
            // The caller's verified broker grants, never a supplied server path.
            if state.owner
                || args.get("root_path").is_some()
                || args.get("workspace_path").is_some()
            {
                return Err(Error::InvalidInput.into());
            }
            let rows = project_list(db, state).await?;
            let status = match rows.len() {
                0 => "unregistered",
                1 => "registered",
                _ => "ambiguous",
            };
            Ok(json!({"state":status,"projects":rows}))
        }
        Read::Taxonomy(p) => Ok(taxonomy::read_version(db, p, args["revision"].as_i64()).await?),
        Read::Policy(p) => {
            let project = project(db, p).await?;
            let current = project["policy_revision"].as_i64().ok_or(Error::Conflict)?;
            let version = args["revision"].as_i64().unwrap_or(current);
            let policy = if args.get("revision").is_none() {
                let kind = if let Some(task) = args.get("task_id") {
                    let task = tickets::raw(db, p, id(task)?).await?;
                    task["kind"].as_str().unwrap_or("work").to_owned()
                } else {
                    String::new()
                };
                effective_policy(&project["policy"], &kind)
            } else if version == current {
                project["policy"].clone()
            } else {
                sqlx::query_scalar(
                    "SELECT details->'policy' FROM checklist.project_revisions
                    WHERE project_id=$1 AND family='policy_revision' AND version=$2",
                )
                .bind(p)
                .bind(version)
                .fetch_optional(&mut *db)
                .await?
                .ok_or(Error::NotFound)?
            };
            Ok(json!({"policy":policy,"revision":version}))
        }
        Read::Epics(p) => epics::list(db, p, args, state).await,
        Read::Tickets(_) | Read::Triages(_) => unreachable!("route supplies a content validator"),
        Read::Ticket(p, t) => Ok(tickets::get(db, p, t).await?),
        Read::Relations(p, t) => Ok(tickets::relation_list(db, p, t).await?),
    }
}

pub(crate) fn effective_policy(raw: &Value, kind: &str) -> Value {
    let mut policy = raw.clone();
    let preset = raw["routing_preset"].as_str().unwrap_or("shared");
    let defaults = vec![json!("codex"), json!("claude")];
    let allowed = raw["allowed_providers"].as_array().unwrap_or(&defaults);
    let mut roles = json!({});
    for role in ["coordinator", "implementer", "reviewer"] {
        let preferred = match (role, preset) {
            ("implementer", p) if p != "shared" => Some("codex"),
            ("coordinator", "claude_coordinates") => Some("claude"),
            ("coordinator", "codex_led") => Some("codex"),
            _ => None,
        };
        let providers: Vec<_> = allowed
            .iter()
            .filter(|provider| preferred.is_none_or(|p| *provider == p))
            .collect();
        roles[role] = json!({"providers":providers,"preferred_provider":providers.first(),"preferred_models":[]});
    }
    policy["routing_preset"] = json!(preset);
    policy["allowed_providers"] = json!(allowed);
    for (field, default) in [
        ("required_gates", json!(["review"])),
        (
            "review_batch_policy",
            json!("complete_passing_independently"),
        ),
        ("task_kind_overrides", json!([])),
        ("allow_human_decision_evidence", json!(false)),
        ("agent_rule_changes", json!("allowed")),
        ("release_set_holds", json!(false)),
    ] {
        if raw.get(field).is_none() {
            policy[field] = default;
        }
    }
    let override_for_kind = raw["task_kind_overrides"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|rule| rule["kind"] == kind);
    for rules in [
        raw.get("roles"),
        override_for_kind.and_then(|rule| rule.get("roles")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_object)
    {
        for (role, rule) in rules {
            roles[role] = rule.clone();
        }
    }
    if let Some(rule) = override_for_kind {
        for field in ["required_gates", "allow_human_decision_evidence"] {
            if let Some(value) = rule.get(field) {
                policy[field] = value.clone();
            }
        }
    }
    policy["roles"] = roles;
    policy
}

pub(crate) fn operation_method(method: &str) -> Option<&'static str> {
    match method {
        "status_retire" => Some("status_retire"),
        "relation_import" => Some("relation_import"),
        "epic_delete" => Some("epic_delete"),
        "media_type_adopt" => Some("media_type_adopt"),
        "media_type_retire" => Some("media_type_retire"),
        _ => None,
    }
}

pub(crate) async fn write(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    actor: &Actor,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    write_with_origin(db, method, pid, args, actor, None).await
}

pub(crate) async fn write_with_origin(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    actor: &Actor,
    t3_origin: Option<&Origin>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    if operation_method(method).is_some() {
        let data = json!({"args":args,"owner_proof_id":actor.proof});
        let fits: bool = sqlx::query_scalar("SELECT octet_length($1::jsonb::text) <= 262144")
            .bind(&data)
            .fetch_one(db)
            .await?;
        if !fits {
            return Ok(TransactionWork::new(CommandOutcome::Complete(
                Terminal::Failure {
                    code: "RESULT_TOO_LARGE".into(),
                    body: None,
                },
            )));
        }
        return Ok(TransactionWork::new(CommandOutcome::Queue {
            intent: ReceiptBody::Inline(data),
        }));
    }
    let work = execute_with_origin(db, method, pid, args, actor, t3_origin).await?;
    Ok(TransactionWork {
        outcome: CommandOutcome::Complete(work.outcome),
        events: work.events,
        wake_jobs: work.wake_jobs,
        protected_refcount: work.protected_refcount,
    })
}

pub(crate) async fn execute(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    actor: &Actor,
) -> Result<TransactionWork<Terminal>, Error> {
    execute_with_origin(db, method, pid, args, actor, None).await
}

async fn execute_with_origin(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    actor: &Actor,
    t3_origin: Option<&Origin>,
) -> Result<TransactionWork<Terminal>, Error> {
    let mut events = Vec::new();
    let result = apply_with_origin(db, method, pid, args, actor, &mut events, t3_origin).await;
    match result {
        Ok(value) => {
            let body = receipt_payload(db, value).await?;
            let mut work = TransactionWork::new(Terminal::Success(body));
            work.events = events;
            Ok(work)
        }
        Err(Fault::Rule(code, details)) => Ok(TransactionWork::new(Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        })),
        Err(Fault::Store(error))
            if method == "epic_delete" && matches!(error.sqlstate(), Some("55P03" | "57014")) =>
        {
            Ok(TransactionWork::new(Terminal::Failure {
                code: "EPIC_HISTORY_UNPROVEN".into(),
                body: Some(ReceiptBody::Inline(json!({}))),
            }))
        }
        Err(Fault::Store(error)) => Err(error),
    }
}

pub(crate) async fn apply(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    apply_with_origin(db, method, pid, args, actor, events, None).await
}

async fn apply_with_origin(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
    t3_origin: Option<&Origin>,
) -> CommandResult {
    let reference_lock = if matches!(method, "epic_delete" | "relation_import") {
        "SELECT index_ready FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE"
    } else {
        "SELECT index_ready FROM checklist.epic_reference_fence WHERE singleton FOR SHARE"
    };
    if method == "epic_delete" {
        sqlx::query("SET LOCAL lock_timeout='250ms'")
            .execute(&mut *db)
            .await?;
    }
    let indexed: bool = sqlx::query_scalar(reference_lock)
        .fetch_one(&mut *db)
        .await?;
    if method == "project_create" {
        if actor.proof.is_none() || pid.is_some() {
            return Err(Fault::code("FORBIDDEN"));
        }
        return create(db, args, actor, events).await;
    }
    let pid = pid.ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    lock_project_work(db, pid).await?;
    let current = project(db, pid).await?;
    if current["archived"] == true && method != "project_archive" {
        return Err(Fault::code("PROJECT_ARCHIVED"));
    }
    let gated = method.starts_with("project_")
        || method.starts_with("status_")
        || method.starts_with("tag_")
        || matches!(method, "epic_delete" | "relation_import" | "task_archive");
    if gated && actor.proof.is_none() && current["policy"]["agent_rule_changes"] == "owner_only" {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    if let Some(validator) = args["if_match"].as_str() {
        require_current_tag(db, pid, method, args, actor, validator, t3_origin).await?;
    }
    match method {
        "project_edit" | "project_archive" => {
            edit(db, pid, current, args, method, actor, events).await
        }
        "status_create" | "status_edit" | "status_retire" | "tag_create" | "tag_edit"
        | "tag_retire" => taxonomy::write(db, pid, method, args, actor, events).await,
        "epic_create" | "epic_edit" | "group_membership" => {
            epics::write(db, pid, method, args, actor, events).await
        }
        "epic_delete" if !indexed => Err(Fault::code("EPIC_HISTORY_UNPROVEN")),
        "epic_delete" => epics::delete(db, pid, args, actor, events).await,
        _ => tickets::write(db, pid, method, args, actor, events).await,
    }
}

/// Project workflow writers share this row, including future claim and Triage fragments.
pub async fn lock_project_work(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    const LOCK: &str =
        "SELECT project_id::text FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE";
    if sqlx::query_scalar::<_, String>(LOCK)
        .bind(project)
        .fetch_optional(&mut *db)
        .await?
        .is_some()
    {
        return Ok(());
    }
    // A historical project can predate the current fence producers. Install
    // the same stable lock row lazily, under the write transaction.
    sqlx::query(
        "INSERT INTO checklist.project_work_fences(project_id)
         SELECT id FROM checklist.projects WHERE id=$1 ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .execute(&mut *db)
    .await?;
    sqlx::query_scalar::<_, String>(LOCK)
    .bind(project)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(())
}

pub(crate) async fn create(
    db: &mut PgConnection,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    let name = string(&args["name"], 200, false)?;
    let prefix = key_prefix(args["key_prefix"].as_str().unwrap_or("TASK"))
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if args.get("root_path").is_some() {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    let id = new_id();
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
    sqlx::query("INSERT INTO checklist.projects
        (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,context_revision,
         closed_days,next_ticket_number,next_epic_number,next_triage_number,created_at,updated_at,details)
        VALUES ($1,1,$2,$3,'allowed',1,1,1,1,30,1,1,1,statement_timestamp(),statement_timestamp(),$4)")
        .bind(&id).bind(name).bind(prefix).bind(details).execute(&mut *db).await?;
    for query in [
        "INSERT INTO checklist.project_work_fences VALUES ($1)",
        "INSERT INTO checklist.project_removal_fences(project_id) VALUES ($1)",
    ] {
        sqlx::query(query).bind(&id).execute(&mut *db).await?;
    }
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
        VALUES ($1,$2,$3,'{}')",
    )
    .bind(&id)
    .bind(&actor.issuer)
    .bind(actor.generation)
    .execute(&mut *db)
    .await?;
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
    events.push(actor.event(
        &id,
        &id,
        "project",
        "project_created",
        1,
        json!({"name":name,"origin":actor.origin()}),
    ));
    Ok(project(db, &id).await?)
}

async fn edit(
    db: &mut PgConnection,
    pid: &str,
    current: Value,
    args: &Value,
    method: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    revision(args, current["revision"].as_i64().ok_or(Error::Conflict)?)?;
    if args.get("root_path").is_some() {
        return Err(Fault::code(if actor.proof.is_some() {
            "FILE_ACCESS_REQUIRED"
        } else {
            "HUMAN_CHANNEL_REQUIRED"
        }));
    }
    let name = match args.get("name") {
        Some(value) => string(value, 200, false)?,
        None => string(&current["name"], 200, false)?,
    };
    let prefix = match args.get("key_prefix") {
        Some(value) => {
            let raw = string(value, 12, false)?;
            if key_prefix(raw).as_deref() != Some(raw) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            raw
        }
        None => string(&current["key_prefix"], 12, false)?,
    };
    let mut archived = current["archived"] == true;
    if method == "project_archive" {
        archived = args["archived"].as_bool().unwrap_or(true);
        if archived && current["archived"] != true {
            require_no_active_work(db, pid).await?;
        }
    }
    let mut patch = json!({});
    for (field, choices) in [
        (
            "icon",
            &[
                "folder",
                "checklist",
                "gamecontroller",
                "app",
                "leaf",
                "tram",
                "sparkles",
                "hammer",
                "moon.stars",
                "film",
            ][..],
        ),
        (
            "accent",
            &[
                "system", "teal", "blue", "purple", "orange", "green", "pink",
            ],
        ),
        ("alert_override", &["inherit", "needs_you", "quiet"]),
    ] {
        if let Some(value) = args.get(field) {
            if !value.as_str().is_some_and(|s| choices.contains(&s)) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            patch[field] = value.clone();
        }
    }
    for (field, default) in [("brief", json!("")), ("pinned_decisions", json!([]))] {
        if let Some(value) = args.get(field) {
            match field {
                "brief" => {
                    string(value, 65_536, true)?;
                }
                _ if !value.is_array() => return Err(Fault::code("INVALID_INPUT")),
                _ => (),
            }
            if value != current.get(field).unwrap_or(&default) {
                return Err(Fault::Rule(
                    "CONTEXT_CHANGE_UNAVAILABLE",
                    json!({"field":field}),
                ));
            }
        }
    }
    if let Some(view) = args.get("default_view") {
        if view.as_object().map_or(0, |fields| fields.len()) != 2
            || !matches!(view["group_by"].as_str(), Some("none" | "status" | "epic"))
            || !matches!(
                view["order_by"].as_str(),
                Some("manual" | "priority" | "updated_desc")
            )
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        patch["default_view"] = view.clone();
    }
    if let Some(defaults) = args.get("capture_defaults") {
        validate_capture_defaults(defaults)?;
        patch["capture_defaults"] = defaults.clone();
    }
    let settings = crate::owner_settings_slice::SettingsPatch::from_arguments(args)?;
    let settings_changed = settings.ticket_cleanup.is_some() || settings.work_health_settings.is_some();
    let rev: i64 = sqlx::query_scalar(
        "UPDATE checklist.projects SET revision=revision+1, name=$2,
        key_prefix=$3, archived=$4, updated_at=statement_timestamp(), details=details || $5,
        settings_revision=settings_revision+CASE WHEN $6 THEN 1 ELSE 0 END
        WHERE id=$1 RETURNING revision::bigint",
    )
    .bind(pid)
    .bind(name)
    .bind(prefix)
    .bind(archived)
    .bind(patch)
    .bind(settings_changed)
    .fetch_one(&mut *db)
    .await?;
    crate::owner_settings_slice::apply_settings_patch(db, pid, &settings).await?;
    let updated = project(db, pid).await?;
    let mut data = json!({"origin":actor.origin()});
    if let Some(reason) = args.get("reason") {
        let reason = string(reason, 4000, true)?;
        if !reason.trim().is_empty() {
            data["reason"] = json!(reason);
        }
    }
    events.push(actor.event(pid, pid, "project", "project_updated", rev, data));
    Ok(updated)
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

const MAX_RECEIPT_BYTES: usize = 16 * 1024 * 1024;
const PART_BYTES: usize = 256 * 1024;

async fn receipt_payload(db: &mut PgConnection, value: Value) -> Result<ReceiptBody, Error> {
    let bytes = serde_json::to_vec(&value).map_err(|_| Error::InvalidInput)?;
    if bytes.len() < PART_BYTES / 2 {
        return Ok(ReceiptBody::Inline(value));
    }
    Ok(ReceiptBody::Payload(
        crate::media_authoring::records::save_payload(db, &bytes).await?,
    ))
}

pub(crate) async fn read_receipt_payload(db: &mut PgConnection, id: Uuid) -> Result<Value, Error> {
    let raw = read_raw_receipt_payload(db, id).await?;
    serde_json::from_str(raw.get()).map_err(|_| Error::Conflict)
}

pub(crate) async fn read_raw_receipt_payload(
    db: &mut PgConnection, id: Uuid,
) -> Result<Box<serde_json::value::RawValue>, Error> {
    let (size, digest, count): (i64, Vec<u8>, i32) = sqlx::query_as(
        "SELECT bytes::bigint,sha256::bytea,part_count FROM checklist.payloads WHERE id=$1",
    )
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::ResultExpired)?;
    if !(1..=MAX_RECEIPT_BYTES as i64).contains(&size) || !(1..=64).contains(&count) {
        return Err(Error::Conflict);
    }
    use futures_util::TryStreamExt;
    let mut rows = sqlx::query_as::<_, (i32, Vec<u8>)>(
        "SELECT ordinal,data FROM checklist.payload_parts
        WHERE payload_id=$1 ORDER BY ordinal LIMIT $2",
    )
    .bind(id)
    .bind(i64::from(count) + 1)
    .fetch(db);
    let mut ordinal = 0;
    let mut bytes = Vec::with_capacity(size as usize);
    while let Some((position, part)) = rows.try_next().await? {
        if position != ordinal || bytes.len().saturating_add(part.len()) > size as usize {
            return Err(Error::Conflict);
        }
        bytes.extend_from_slice(&part);
        ordinal += 1;
    }
    if ordinal != count {
        return Err(Error::Conflict);
    }
    if bytes.len() != size as usize
        || ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref() != digest
    {
        return Err(Error::Conflict);
    }
    serde_json::value::RawValue::from_string(String::from_utf8(bytes).map_err(|_| Error::Conflict)?)
        .map_err(|_| Error::Conflict)
}

pub(crate) fn resource_etag(
    binding: &Value,
    method: &str,
    project: Option<&str>,
    args: &Value,
    data: &Value,
    content_validator: Option<&str>,
) -> Result<String, Error> {
    let mut stable = data.clone();
    if content_validator.is_some() {
        let value = if stable.get("tickets_page").is_some() {
            &mut stable["tickets_page"]
        } else {
            &mut stable
        };
        if let Some(value) = value.as_object_mut() {
            for key in ["next_cursor", "previous_cursor", "content_cursor"] {
                value.remove(key);
            }
        }
    }
    let rev = data["revision"].as_i64().unwrap_or(1);
    let digest = Digest::canonical(&(binding, method, project, args, stable, content_validator))?;
    Ok(format!("\"{rev}-{digest}\""))
}

pub(crate) async fn project_ticket(
    db: &mut PgConnection,
    project: &str,
    ticket: &mut Value,
    owner: bool,
    t3_origin: Option<&Origin>,
) -> Result<(), Fault> {
    crate::native_handoff::project_ticket(db, project, ticket).await?;
    if owner {
        let task = ticket["id"].as_str().ok_or(Error::Conflict)?.to_owned();
        ticket["owner_note_destination"] = crate::communication::owner_note_destination(
            db, project, &task, true,
        ).await?;
        ticket["t3"] = crate::agents::t3::ticket_hint(db, t3_origin, project, &task).await?;
    }
    Ok(())
}

async fn require_current_tag(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    actor: &Actor,
    validator: &str,
    t3_origin: Option<&Origin>,
) -> Result<(), Fault> {
    if !matches!(
        method,
        "task_edit" | "task_transition" | "task_archive" | "task_link"
    ) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let reference = if let Some(task) = args.get("task_id") {
        id(task)?
    } else {
        string(&args["key"], 4000, false)?
    };
    let mut task = tickets::get(db, project, reference).await?;
    project_ticket(db, project, &mut task, actor.proof.is_some(), t3_origin).await?;
    let (incarnation, epoch, generation): (Uuid, i64, i64) = sqlx::query_as(
        "SELECT i.incarnation,i.authority_epoch::bigint,g.generation::bigint
        FROM checklist.installation i JOIN checklist.project_grants g ON g.project_id=$1
        WHERE i.singleton AND g.issuer_id=$2 AND g.revoked_at IS NULL",
    )
    .bind(project)
    .bind(&actor.issuer)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    let audience = if actor.proof.is_some() {
        "owner"
    } else {
        "agent"
    };
    let bind = json!([
        incarnation,
        epoch,
        audience,
        actor.issuer,
        actor.generation,
        actor.key_version,
        [[project, generation]]
    ]);
    let etag = resource_etag(&bind, "task_get", Some(project), &json!({}), &task, None)?;
    if validator != etag {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision":task["revision"]}),
        ));
    }
    Ok(())
}

