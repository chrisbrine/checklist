//! Shared project records and effective policy over an admitted connection.

use checklist_domain::identity::{Digest, InvalidIdentity, identifier_valid};
use checklist_store_core::{AuthError, Error};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub mod inspection_snapshot;
pub mod workspace;

macro_rules! project_fields {
    () => {
        "details || jsonb_strip_nulls(jsonb_build_object(
    'id',id,'project_id',id,'name',name,'key_prefix',key_prefix,'revision',revision,
    'archived',archived,'policy_revision',policy_revision,'settings_revision',settings_revision,
    'context_revision',context_revision,'taxonomy_revision',taxonomy_revision,
    'next_number',next_ticket_number,'next_epic_number',next_epic_number,
    'next_triage_number',next_triage_number,'created_at',created_at,'updated_at',updated_at,
    'policy',COALESCE(details->'policy','{}'::jsonb) ||
        jsonb_build_object('agent_rule_changes',agent_rule_changes)))"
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
    Attachments(&'a str, &'a str),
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
            | Self::Attachments(p, _)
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
            Self::Attachments(_, _) => "attachment_list",
            Self::Relations(_, _) => "relation_list",
        }
    }
}

pub struct ResourceView {
    pub data: Value,
    pub etag: String,
}

#[derive(Debug)]
pub enum Fault {
    Store(Error),
    Rule(&'static str, Value),
}

impl Fault {
    pub fn code(code: &'static str) -> Self {
        Self::Rule(code, json!({}))
    }

    pub fn stale_evidence(reason: &str, expected: Value, actual: Value, next_step: &str) -> Self {
        Self::Rule(
            "EVIDENCE_STALE",
            json!({"reason":reason,"expected":expected,"actual":actual,"next_step":next_step}),
        )
    }

    pub fn claim_recovery_required(attempt: &str) -> Self {
        Self::Rule(
            "CLAIM_RECOVERY_REQUIRED",
            json!({"current_attempt_id":attempt,"holder_is_caller":true,"recovery_tool":"work_takeover",
                "source_recapture_tool":"work_source_capture"}),
        )
    }

    pub fn policy_ack_required(details: &Value) -> Self {
        let next_tool = if details["last_checkpoint"].is_null()
            || details["last_checkpoint"] == details["pending_policy_checkpoint"]
        {
            "work_checkpoint"
        } else {
            "policy_acknowledge"
        };
        Self::Rule(
            "POLICY_ACK_REQUIRED",
            json!({"policy_revision":details["pending_policy_revision"],
                "next_tool":next_tool,"acknowledgment_tool":"policy_acknowledge"}),
        )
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

pub type CommandResult = Result<Value, Fault>;

pub fn id(value: &Value) -> Result<&str, Fault> {
    value
        .as_str()
        .filter(|value| identifier_valid(value))
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

pub fn string(value: &Value, limit: usize, allow_empty: bool) -> Result<&str, Fault> {
    value
        .as_str()
        .filter(|value| {
            value.len() <= limit
                && !value.contains('\0')
                && (allow_empty || !value.trim().is_empty())
        })
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

pub fn revision(args: &Value, current: i64) -> Result<(), Fault> {
    match args.get("expected_revision").and_then(Value::as_i64) {
        Some(expected) if expected > 0 && expected == current => Ok(()),
        Some(_) => Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision":current}),
        )),
        None => Err(Fault::code("REVISION_REQUIRED")),
    }
}

pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

pub async fn project(db: &mut PgConnection, pid: &str) -> Result<Value, Error> {
    sqlx::query_scalar(concat!(
        "SELECT ",
        project_fields!(),
        " FROM checklist.projects WHERE id=$1"
    ))
    .bind(pid)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)
}

pub async fn project_list(
    db: &mut PgConnection,
    grants: &[(String, i64)],
) -> Result<Vec<Value>, Error> {
    let (ids, generations): (Vec<_>, Vec<_>) = grants
        .iter()
        .map(|(id, generation)| (id.as_str(), *generation))
        .unzip();
    Ok(sqlx::query_scalar(concat!(
        "SELECT (",
        project_fields!(),
        ") || ",
        include_str!("project_catalog.sql")
    ))
    .bind(&ids)
    .bind(&generations)
    .fetch_all(db)
    .await?)
}

pub fn effective_policy(raw: &Value, kind: &str) -> Value {
    let mut policy = raw.clone();
    let preset = raw["routing_preset"].as_str().unwrap_or("shared");
    let defaults = vec![json!("codex"), json!("claude")];
    let allowed = raw["allowed_providers"].as_array().unwrap_or(&defaults);
    let mut roles = default_roles(preset, allowed);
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

fn default_roles(preset: &str, allowed: &[Value]) -> Value {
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
    roles
}

pub fn resource_etag(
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

mod actor;
pub mod compatibility_policy;
pub mod context;
pub mod epics;

pub use actor::{Actor, ReadState};
