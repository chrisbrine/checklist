use super::{
    Admission, DECISION, Fault, LINK, Method, Record, actor, exact_revision, get, item, media,
    new_record, observe, observed_manifest, round, rule, string, timestamp,
};
use crate::{Error, events::EventDraft, projects};
use checklist_domain::media_decisions::{entity, text};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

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

pub(super) async fn apply(
    db: &mut PgConnection,
    project: &str,
    method: Method,
    args: &Value,
    auth: &Admission,
    command_id: &str,
    events: &mut Vec<EventDraft>,
) -> Result<Value, Fault> {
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
    let destination = if create {
        let epic = epic(db, project, args).await?;
        if args["preview_digest"] != digest(&round, &manifest, epic, &entries) {
            return Err(rule("MEDIA_REWORK_PREVIEW_CHANGED"));
        }
        Destination::Create(epic)
    } else if args.get("task_id").is_some() == args.get("reason").is_some() {
        return Err(rule("INVALID_INPUT"));
    } else if args.get("task_id").is_some() {
        let id = entity(&args["task_id"]).map_err(rule)?;
        Destination::Ticket(id, open_ticket_key(db, project, id).await?)
    } else {
        Destination::Reason(text(&args["reason"], 4000).map_err(rule)?)
    };
    let mut rows = Vec::new();
    let mut created = Vec::new();
    let mut reused = Vec::new();
    for entry in entries {
        if let Some(existing) = link(db, &entry, create).await? {
            if !destination.matches(&existing) {
                return Err(rule("MEDIA_FOLLOW_UP_EXISTS"));
            }
            reused.push(existing.id().to_owned());
            rows.push(existing.body);
            continue;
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
        match &destination {
            Destination::Create(epic) => {
                let task =
                    create_ticket(db, &round, &entry, epic, auth, command_id, events).await?;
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
    }
    let mut reply = json!({"id":round.id(),"links":rows,"reused_link_ids":reused});
    reply[if create {
        "created_task_ids"
    } else {
        "created_link_ids"
    }] = json!(created);
    Ok(reply)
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
    auth: &Admission,
    command_id: &str,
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
    let actor = projects::Actor {
        principal: auth.principal.clone(),
        issuer: auth.issuer.clone(),
        proof: auth.proof,
        generation: auth.binding["generation"].as_i64().ok_or(Error::Conflict)?,
        key_version: i32::try_from(
            auth.binding["key_version"]
                .as_i64()
                .ok_or(Error::Conflict)?,
        )
        .map_err(|_| Error::Conflict)?,
        command_id: command_id.into(),
    };
    let result = projects::execute(
        db,
        "task_create",
        Some(round.project()),
        &json!({"title":entry.title,"brief":brief,"epic_id":epic,"kind":"work"}),
        &actor,
    )
    .await?;
    use crate::admission::{ReceiptBody, Terminal};
    match result.outcome {
        Terminal::Success(ReceiptBody::Inline(task)) => {
            events.extend(result.events);
            Ok(task)
        }
        Terminal::Success(ReceiptBody::Payload(id)) => {
            events.extend(result.events);
            Ok(projects::read_receipt_payload(db, id).await?)
        }
        Terminal::Failure { .. } => Err(rule("MEDIA_CAPTURE_INCOMPLETE")),
    }
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct FinishSummary {
    counts: std::collections::BTreeMap<String, u64>,
    tickets: Vec<String>,
    reasons: Vec<String>,
    needs_look: Vec<String>,
}

impl FinishSummary {
    fn merge(&mut self, page: Self) {
        for (kind, count) in page.counts {
            *self.counts.entry(kind).or_default() += count;
        }
        self.tickets.extend(page.tickets);
        self.reasons.extend(page.reasons);
        self.needs_look.extend(page.needs_look);
    }

    fn close(mut self, round: &mut Record, manifest: &Record, actor: &Value) {
        for kind in [
            "accepted",
            "excluded",
            "changes_requested",
            "needs_look",
            "rework_linked",
            "worker_reason",
            "no_follow_up",
        ] {
            self.counts.entry(kind.into()).or_default();
        }
        round.body["state"] = json!("closed");
        round.body["closed_by"] = actor.clone();
        round.body["closure"] = json!({"manifest_id":manifest.id(),"manifest_digest":manifest.body["digest"],
            "closed_at":timestamp(),"counts":self.counts,"rework_link_ids":self.tickets,
            "worker_reason_link_ids":self.reasons,"needs_look_item_ids":self.needs_look});
    }
}

async fn finish(
    db: &mut PgConnection,
    round: &mut Record,
    manifest: &Record,
    actor: &Value,
) -> Result<(), Fault> {
    let mut summary = FinishSummary::default();
    let mut ordinal = 0;
    while let Some(members) = media::manifest::manifest_member_page(db, manifest, ordinal).await? {
        summary.merge(finish_members(db, round, manifest, members, actor, None).await?);
        ordinal += 1;
    }
    summary.close(round, manifest, actor);
    Ok(())
}

async fn finish_members(
    db: &mut PgConnection,
    round: &mut Record,
    manifest: &Record,
    members: Vec<Value>,
    actor: &Value,
    system_task: Option<&str>,
) -> Result<FinishSummary, Fault> {
    let mut summary = FinishSummary::default();
    for member in members {
        let item = item(db, round, &member["item_id"]).await?;
        if !item.body["last_decision_id"].is_string() {
            return Err(rule("MEDIA_UNRESOLVED"));
        }
        let decision = get(
            db,
            round.project(),
            DECISION,
            &item.body["last_decision_id"],
        )
        .await?;
        let disposition = string(&decision.body["disposition"])?;
        if decision.body["review_basis_signature"] != member["review_basis_signature"]
            || !matches!(
                disposition,
                "accepted" | "excluded" | "changes_requested" | "needs_look"
            )
        {
            return Err(rule("MEDIA_UNRESOLVED"));
        }
        *summary.counts.entry(disposition.into()).or_default() += 1;
        if disposition == "needs_look" {
            summary.needs_look.push(item.id().to_owned());
        } else if disposition == "changes_requested" {
            let link = link_for(db, round.project(), decision.id(), false).await?;
            let kind = if let Some(link) = link {
                let kind = if link.body["task_id"].is_string() {
                    summary.tickets.push(link.id().to_owned());
                    "rework_linked"
                } else {
                    summary.reasons.push(link.id().to_owned());
                    "worker_reason"
                };
                if system_task.is_none()
                    || !super::array(&round.body["record_references"]).contains(&link.reference())
                {
                    round.append_reference(&link)?;
                }
                kind
            } else if decision.body["no_follow_up_reason"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            {
                "no_follow_up"
            } else if let Some(task) = system_task {
                let task = item.body["task_id"]
                    .as_str()
                    .or(round.body["task_id"].as_str())
                    .unwrap_or(task);
                let link = Record {
                    family: LINK,
                    body: json!({"id":uuid::Uuid::new_v4(),"project_id":round.project(),"revision":1,
                        "round_id":round.id(),"item_id":item.id(),"decision_id":decision.id(),
                        "target_id":member["target_id"],"review_basis_signature":member["review_basis_signature"],
                        "manifest_id":manifest.id(),"state":"worker_reason","system_task_id":task,
                        "follow_up_reason":format!("Linked task {task} is Done."),"actor":actor,
                        "origin":"system","author":"system","author_session_id":"system","created_at":timestamp(),
                        "record_references":[round.reference(),item.reference(),decision.reference(),
                            {"type":media::TARGET,"id":member["target_id"],"revision":1},manifest.reference(),
                            {"type":"task","id":task}]}),
                };
                media::insert_record(db, &link, None).await?;
                summary.reasons.push(link.id().to_owned());
                round.append_reference(&link)?;
                "worker_reason"
            } else {
                return Err(rule("MEDIA_UNRESOLVED"));
            };
            *summary.counts.entry(kind.into()).or_default() += 1;
        }
    }
    Ok(summary)
}

pub(super) struct TerminalPage<'a> {
    pub trigger: &'a str,
    pub ordinal: u64,
    pub task: &'a str,
    pub actor: &'a Value,
}

pub(super) async fn terminal_finish_page(
    db: &mut PgConnection,
    round: &mut Record,
    manifest: &Record,
    members: Vec<Value>,
    page: TerminalPage<'_>,
) -> Result<(), Fault> {
    let summary = finish_members(db, round, manifest, members, page.actor, Some(page.task)).await?;
    let id = checklist_domain::identity::Digest::canonical(&(
        page.trigger,
        round.id(),
        manifest.id(),
        page.ordinal,
    ))
    .map_err(Error::from)?;
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,project_id,family,revision,subject_id,state,created_at,details)
         VALUES($1,$2,'media_terminal_finish_page',1,$3,'complete',clock_timestamp(),$4)
         ON CONFLICT(id) DO UPDATE SET details=excluded.details, revision=checklist.internal_receipts.revision+1",
    ).bind(id.to_string()).bind(round.project()).bind(page.trigger)
      .bind(json!({"round":round.id(),"manifest":manifest.id(),"ordinal":page.ordinal,"summary":summary}))
      .execute(db).await?;
    Ok(())
}

pub(super) async fn terminal_finish(
    db: &mut PgConnection,
    round: &mut Record,
    manifest: &Record,
    actor: &Value,
    trigger: &str,
) -> Result<(), Fault> {
    let pages: Vec<Value> = sqlx::query_scalar(
        "SELECT details->'summary' FROM checklist.internal_receipts
         WHERE project_id=$1 AND family='media_terminal_finish_page' AND subject_id=$2
           AND details->>'round'=$3 AND details->>'manifest'=$4
         ORDER BY (details->>'ordinal')::bigint",
    )
    .bind(round.project())
    .bind(trigger)
    .bind(round.id())
    .bind(manifest.id())
    .fetch_all(db)
    .await?;
    let mut summary = FinishSummary::default();
    for page in pages {
        summary.merge(serde_json::from_value(page).map_err(|_| Error::Conflict)?);
    }
    summary.close(round, manifest, actor);
    Ok(())
}
