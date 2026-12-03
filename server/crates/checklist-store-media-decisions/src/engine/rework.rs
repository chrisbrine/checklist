use super::{
    Admission, DECISION, Fault, LINK, Method, Record, actor, exact_revision, get, item, media,
    new_record, observe, observed_manifest, round, rule, string,
};
use checklist_domain::media_decisions::{entity, text};
use checklist_store_events::EventDraft;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use std::future::Future;

mod finish;
use finish::finish;
pub(super) use finish::{TerminalPage, terminal_finish, terminal_finish_page};

struct Entry {
    item: Record,
    decision: Record,
    target: Record,
    title: String,
}

async fn entries(
    db: &mut PgConnection,
    args: &Value,
    round: &Record,
    exact: bool,
) -> Result<Vec<Entry>, Fault> {
    let entries = args["items"]
        .as_array()
        .filter(|items| (1..=200).contains(&items.len()))
        .ok_or_else(|| rule("INVALID_INPUT"))?;
    let mut ids = BTreeSet::new();
    let mut result = Vec::with_capacity(entries.len());
    for row in entries {
        if row
            .as_object()
            .is_none_or(|entry| entry.len() != if exact { 3 } else { 1 })
            || !ids.insert(entity(&row["item_id"]).map_err(rule)?)
        {
            return Err(rule("INVALID_INPUT"));
        }
        let item = item(db, round, &row["item_id"]).await?;
        if exact {
            entity(&row["decision_id"]).map_err(rule)?;
            exact_revision(row, &item)?;
        }
        let (target, published) = media::reads::selected_target(db, round, &item).await?;
        if !published || !item.body["last_decision_id"].is_string() {
            return Err(rule("MEDIA_REWORK_INELIGIBLE"));
        }
        let decision = get(
            db,
            round.project(),
            DECISION,
            &item.body["last_decision_id"],
        )
        .await?;
        if decision.body["disposition"] != "changes_requested"
            || decision.body["review_basis_signature"] != target.body["review_basis_signature"]
        {
            return Err(rule("MEDIA_REWORK_INELIGIBLE"));
        }
        if exact && row["decision_id"] != decision.id() {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        let mut title = format!("Rework: {}", string(&target.body["title"])?);
        if title.len() > 2000 {
            title.truncate(title.floor_char_boundary(2000));
        }
        result.push(Entry {
            item,
            decision,
            target,
            title,
        });
    }
    Ok(result)
}

async fn epic<'a>(db: &mut PgConnection, project: &str, args: &'a Value) -> Result<&'a str, Fault> {
    let id = entity(&args["epic_id"]).map_err(rule)?;
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.epics
        WHERE project_id=$1 AND id=$2 AND NOT archived)",
    )
    .bind(project)
    .bind(id)
    .fetch_one(db)
    .await?;
    if !current {
        return Err(rule("INVALID_INPUT"));
    }
    Ok(id)
}

async fn link(
    db: &mut PgConnection,
    entry: &Entry,
    ticket_only: bool,
) -> Result<Option<Record>, Fault> {
    link_for(db, entry.item.project(), entry.decision.id(), ticket_only).await
}

async fn link_for(
    db: &mut PgConnection,
    project: &str,
    decision: &str,
    ticket_only: bool,
) -> Result<Option<Record>, Fault> {
    let id: Option<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.media_records WHERE project_id=$1 AND family='media_rework_link'
          AND details->>'decision_id'=$2 AND (NOT $3 OR task_id IS NOT NULL)
          ORDER BY (task_id IS NOT NULL) DESC, storage_order LIMIT 1",
    ).bind(project).bind(decision).bind(ticket_only).fetch_optional(&mut *db).await?;
    match id {
        Some(id) => Ok(Some(media::get_record(db, project, LINK, &id).await?)),
        None => Ok(None),
    }
}

fn digest(round: &Record, manifest: &Record, epic: &str, entries: &[Entry]) -> String {
    media::canonical::signature(
        &json!({"domain":"media-rework-preview-v1","round_id":round.id(),
            "manifest_id":manifest.id(),"manifest_digest":manifest.body["digest"],"epic_id":epic,
            "items":entries.iter().map(|entry| json!({"item_id":entry.item.id(),"item_revision":entry.item.revision(),
                "decision_id":entry.decision.id(),"target_id":entry.target.id(),"title":entry.title,
                "review_basis_signature":entry.target.body["review_basis_signature"]})).collect::<Vec<_>>()
        }),
    )
}

pub(super) async fn preview(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let round = round(db, project, args).await?;
    if round.body["state"] != "open" || !round.body["manifest_id"].is_string() {
        return Err(rule("MEDIA_ROUND_CLOSED"));
    }
    let manifest = get(db, project, media::MANIFEST, &round.body["manifest_id"]).await?;
    let epic = epic(db, project, args).await?;
    let entries = entries(db, args, &round, false).await?;
    let mut rows = Vec::with_capacity(entries.len());
    for entry in &entries {
        let mut row = json!({"item_id":entry.item.id(),"expected_revision":entry.item.revision(),
            "decision_id":entry.decision.id(),"target_id":entry.target.id(),
            "review_basis_signature":entry.target.body["review_basis_signature"],
            "title":entry.title,"note":entry.decision.body["note"],"action":"create"});
        if let Some(link) = link(db, entry, true).await? {
            row["action"] = json!("reuse");
            row["link_id"] = json!(link.id());
            row["task_id"] = link.body["task_id"].clone();
        }
        rows.push(row);
    }
    Ok(
        json!({"round_id":round.id(),"expected_revision":round.revision(),
        "observed_context_token":media::rounds::token(db, &round, auth).await?,
        "manifest_id":manifest.id(),"manifest_digest":manifest.body["digest"],"epic_id":epic,
        "items":rows,"preview_digest":digest(&round,&manifest,epic,&entries),
        "readiness":"draft","assignment":null}),
    )
}

pub trait TaskCreation {
    fn create(
        &self,
        db: &mut PgConnection,
        project: &str,
        args: Value,
        events: &mut Vec<EventDraft>,
    ) -> impl Future<Output = Result<Value, Fault>> + Send;
}

pub struct ReworkWrite<'a> {
    pub project: &'a str,
    pub method: Method,
    pub args: &'a Value,
    pub auth: &'a Admission,
}

pub async fn apply(
    db: &mut PgConnection,
    request: ReworkWrite<'_>,
    task: &impl TaskCreation,
    events: &mut Vec<EventDraft>,
) -> Result<Value, Fault> {
    let ReworkWrite {
        project,
        method,
        args,
        auth,
    } = request;
    let mut round = round(db, project, args).await?;
    if round.body["state"] != "open" {
        return Err(rule("MEDIA_ROUND_CLOSED"));
    }
    observe(db, args, &round, auth, false).await?;
    let manifest = observed_manifest(db, args, &round).await?;
    if method == Method::RoundFinish {
        finish(db, &mut round, &manifest, &actor(auth)).await?;
        media::replace_head(db, &mut round).await?;
        return Ok(round.body);
    }
    let create = method == Method::ReworkCreate;
    let entries = entries(db, args, &round, true).await?;
    let destination = destination(db, (project, args), &round, &manifest, &entries, create).await?;
    let mut results = LinkResults::default();
    let write = LinkWrite {
        project,
        round: &round,
        manifest: &manifest,
        destination: &destination,
        auth,
        create,
    };
    for entry in entries {
        apply_entry(db, &write, entry, task, events, &mut results).await?;
    }
    let LinkResults {
        rows,
        created,
        reused,
    } = results;
    let mut reply = json!({"id":round.id(),"links":rows,"reused_link_ids":reused});
    reply[if create {
        "created_task_ids"
    } else {
        "created_link_ids"
    }] = json!(created);
    Ok(reply)
}

async fn destination<'a>(
    db: &mut PgConnection,
    scope: (&str, &'a Value),
    round: &Record,
    manifest: &Record,
    entries: &[Entry],
    create: bool,
) -> Result<Destination<'a>, Fault> {
    let (project, args) = scope;
    if create {
        let epic = epic(db, project, args).await?;
        if args["preview_digest"] != digest(round, manifest, epic, entries) {
            return Err(rule("MEDIA_REWORK_PREVIEW_CHANGED"));
        }
        Ok(Destination::Create(epic))
    } else if args.get("task_id").is_some() == args.get("reason").is_some() {
        Err(rule("INVALID_INPUT"))
    } else if args.get("task_id").is_some() {
        let id = entity(&args["task_id"]).map_err(rule)?;
        Ok(Destination::Ticket(
            id,
            open_ticket_key(db, project, id).await?,
        ))
    } else {
        Ok(Destination::Reason(
            text(&args["reason"], 4000).map_err(rule)?,
        ))
    }
}

enum Destination<'a> {
    Create(&'a str),
    Ticket(&'a str, String),
    Reason(&'a str),
}

impl Destination<'_> {
    fn matches(&self, link: &Record) -> bool {
        match self {
            Self::Create(_) => true,
            Self::Ticket(id, _) => link.body["task_id"] == *id,
            Self::Reason(reason) => link.body["follow_up_reason"] == *reason,
        }
    }
}

async fn open_ticket_key(db: &mut PgConnection, project: &str, id: &str) -> Result<String, Fault> {
    let ticket: Option<(String, bool)> = sqlx::query_as(
        "SELECT t.key::text, NOT (t.archived OR t.trashed OR s.category IN ('done','canceled'))
         FROM checklist.tickets t JOIN checklist.statuses s ON (t.project_id,t.status_id)=(s.project_id,s.id)
         WHERE t.project_id=$1 AND t.id=$2",
    ).bind(project).bind(id).fetch_optional(db).await?;
    match ticket {
        Some((key, true)) => Ok(key),
        Some((_, false)) => Err(rule("MEDIA_FOLLOW_UP_INELIGIBLE")),
        None => Err(rule("NOT_FOUND")),
    }
}

async fn create_ticket(
    db: &mut PgConnection,
    round: &Record,
    entry: &Entry,
    epic: &str,
    task: &impl TaskCreation,
    events: &mut Vec<EventDraft>,
) -> Result<Value, Fault> {
    let mut brief = format!(
        "Changes requested in media review round “{}” for “{}”.",
        string(&round.body["title"])?,
        &entry.title[8..]
    );
    if let Some(note) = entry.decision.body["note"].as_str() {
        brief.push_str("\n\nOwner note: ");
        brief.push_str(note);
    }
    brief.push_str(&format!(
        "\n\nLinked to exact owner decision {}.",
        entry.decision.id()
    ));
    task.create(
        db,
        round.project(),
        json!({"title":entry.title,"brief":brief,"epic_id":epic,"kind":"work"}),
        events,
    )
    .await
}

#[derive(Default)]
struct LinkResults {
    rows: Vec<Value>,
    created: Vec<Value>,
    reused: Vec<String>,
}
struct LinkWrite<'a> {
    project: &'a str,
    round: &'a Record,
    manifest: &'a Record,
    destination: &'a Destination<'a>,
    auth: &'a Admission,
    create: bool,
}
async fn apply_entry(
    db: &mut PgConnection,
    write: &LinkWrite<'_>,
    entry: Entry,
    task: &impl TaskCreation,
    events: &mut Vec<EventDraft>,
    results: &mut LinkResults,
) -> Result<(), Fault> {
    let LinkWrite {
        project,
        round,
        manifest,
        destination,
        auth,
        create,
    } = *write;
    let LinkResults {
        rows,
        created,
        reused,
    } = results;
    if let Some(existing) = link(db, &entry, create).await? {
        if !destination.matches(&existing) {
            return Err(rule("MEDIA_FOLLOW_UP_EXISTS"));
        }
        reused.push(existing.id().to_owned());
        rows.push(existing.body);
        return Ok(());
    }
    let mut body = json!({"round_id":round.id(),"item_id":entry.item.id(),"decision_id":entry.decision.id(),
            "target_id":entry.target.id(),"review_basis_signature":entry.target.body["review_basis_signature"],
            "manifest_id":manifest.id(),"state":"linked"});
    let mut refs = vec![
        round.reference(),
        entry.item.reference(),
        entry.decision.reference(),
        entry.target.reference(),
        manifest.reference(),
    ];
    match destination {
        Destination::Create(epic) => {
            let task = create_ticket(db, round, &entry, epic, task, events).await?;
            body["task_id"] = task["id"].clone();
            body["task_key"] = task["key"].clone();
            body["epic_id"] = json!(epic);
            created.push(task["id"].clone());
        }
        Destination::Ticket(id, key) => {
            body["task_id"] = json!(id);
            body["task_key"] = json!(key);
        }
        Destination::Reason(reason) => {
            body["state"] = json!("worker_reason");
            body["follow_up_reason"] = json!(reason);
        }
    }
    if body["task_id"].is_string() {
        refs.push(json!({"type":"task","id":body["task_id"]}));
    }
    let record = new_record(LINK, project, body, refs, auth);
    media::insert_record(db, &record, auth.proof).await?;
    if !create {
        created.push(json!(record.id()));
    }
    rows.push(record.body);
    Ok(())
}
