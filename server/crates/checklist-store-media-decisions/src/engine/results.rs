use super::{
    DECISION, Fault, Method, array, exact_revision, get, item, media, round, round_state, rule,
    string,
};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

struct Sent {
    task: String,
    decision: media::Record,
}

async fn previous(
    db: &mut PgConnection,
    round: &media::Record,
) -> Result<BTreeMap<String, Sent>, Fault> {
    let receipt = &round.body["last_result_sent"];
    let legacy = json!([{"task_id":round.body["task_id"],"decision_ids":receipt["decision_ids"]}]);
    let sends = receipt.get("sends").unwrap_or(&legacy);
    let mut previous = BTreeMap::new();
    for send in array(sends) {
        let Some(task) = send["task_id"].as_str() else {
            continue;
        };
        load_sent_decisions(db, round, task, array(&send["decision_ids"]), &mut previous).await?;
    }
    Ok(previous)
}

async fn load_sent_decisions(
    db: &mut PgConnection, round: &media::Record, task: &str, ids: &[Value], previous: &mut BTreeMap<String, Sent>,
) -> Result<(), Fault> {
    for id in ids {
        let decision = get(db, round.project(), DECISION, id).await?;
        if decision.body["round_id"] != round.id() { return Err(rule("CANONICAL_RECORD_INVALID")); }
        previous.insert(string(&decision.body["item_id"])?.into(), Sent { task: task.into(), decision });
    }
    Ok(())
}

pub fn decision_result_changed(old: &Value, current: &Value) -> bool {
    [
        "disposition",
        "note",
        "winner_id",
        "selection_outcome",
        "review_basis_signature",
        "no_follow_up_reason",
    ]
    .iter()
    .any(|key| old[*key].as_str().unwrap_or("") != current[*key].as_str().unwrap_or(""))
        || (old["none_fit"] == true) != (current["none_fit"] == true)
}

fn line(title: &str, decision: &Value) -> String {
    let label = match decision["disposition"].as_str() {
        Some("accepted") => "Accepted",
        Some("excluded") => "Excluded",
        Some("changes_requested") => "Changes requested",
        Some("withdrawn") => return format!("{title}: Pending — decision withdrawn"),
        _ => "Needs look",
    };
    format!(
        "{title}: {label} — {}",
        decision["note"].as_str().unwrap_or("")
    )
}

fn record_withdrawal(
    baseline: &mut BTreeMap<String, Sent>,
    notes: &mut BTreeMap<String, Vec<String>>,
    item_id: &str,
    title: &str,
    decision: &Value,
) {
    if let Some(old) = baseline.remove(item_id) {
        notes
            .entry(old.task)
            .or_default()
            .push(line(title, decision));
    }
}

pub trait ResultMessage {
    fn append(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
        body: &str,
        events: &mut Vec<EventDraft>,
    ) -> impl Future<Output = Result<Value, Fault>> + Send;
}

pub async fn send(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    sender: &impl ResultMessage,
    events: &mut Vec<EventDraft>,
) -> Result<Value, Fault> {
    let mut round = round(db, project, args).await?;
    round_state(&round, Method::RoundSendResult)?;
    exact_revision(args, &round)?;
    let fallback = round.body["task_id"].as_str();
    let Start {
        items,
        explicit,
        mut pending,
        previous_destinations,
        has_receipt,
    } = start(db, project, &round).await?;
    gather(db, project, &round, fallback, &mut pending).await?;
    let Pending {
        baseline,
        notes,
        decided,
    } = pending;
    let unsent = if fallback.is_some() {
        0
    } else {
        items - explicit
    };
    if notes.is_empty() {
        return Err(rule(if has_receipt {
            "MEDIA_ROUND_NOTHING_NEW"
        } else if items == unsent {
            "MEDIA_ROUND_NO_TASK"
        } else if !decided {
            "MEDIA_ROUND_NO_DECISIONS"
        } else {
            "MEDIA_ROUND_NOTHING_NEW"
        }));
    }

    let changed_only = notes
        .keys()
        .all(|task| previous_destinations.contains(task));
    let (sends, sent_at) = dispatch(db, project, &mut round, sender, events, notes).await?;
    finish(
        db,
        project,
        &mut round,
        baseline,
        SentBatch {
            sends,
            sent_at,
            unsent,
            changed_only,
            explicit,
        },
    )
    .await
}

async fn ticket_key(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    require_live: bool,
) -> Result<String, Fault> {
    let (key, purged): (String, bool) = sqlx::query_as(
        "SELECT key::text,purged FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(task)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    if require_live && purged {
        return Err(rule("TICKET_PURGED"));
    }
    Ok(key)
}

struct Pending {
    baseline: BTreeMap<String, Sent>,
    notes: BTreeMap<String, Vec<String>>,
    decided: bool,
}
struct SentBatch {
    sends: Vec<Value>,
    sent_at: Value,
    unsent: i64,
    changed_only: bool,
    explicit: i64,
}
async fn gather(
    db: &mut PgConnection,
    project: &str,
    round: &media::Record,
    fallback: Option<&str>,
    pending: &mut Pending,
) -> Result<(), Fault> {
    if !round.body["manifest_id"].is_string() {
        return Ok(());
    }
    let manifest = get(db, project, media::MANIFEST, &round.body["manifest_id"]).await?;
    let mut page = 0;
    while let Some(members) = media::manifest::manifest_member_page(db, &manifest, page).await? {
        for member in members {
            gather_member(db, project, round, &member, fallback, pending).await?;
        }
        page += 1;
    }
    Ok(())
}
async fn gather_member(
    db: &mut PgConnection,
    project: &str,
    round: &media::Record,
    member: &Value,
    fallback: Option<&str>,
    pending: &mut Pending,
) -> Result<(), Fault> {
    let Pending {
        baseline,
        notes,
        decided,
    } = pending;
    let item = item(db, round, &member["item_id"]).await?;
    if !item.body["last_decision_id"].is_string() {
        return Ok(());
    }
    let decision = get(db, project, DECISION, &item.body["last_decision_id"]).await?;
    if decision.body["review_basis_signature"] != member["review_basis_signature"] {
        return Ok(());
    }
    if !matches!(
        decision.body["disposition"].as_str(),
        Some("accepted" | "excluded" | "changes_requested" | "needs_look" | "withdrawn")
    ) {
        return Err(rule("CANONICAL_RECORD_INVALID"));
    }
    let target = get(db, project, media::TARGET, &member["target_id"]).await?;
    let title = target.body["title"].as_str().unwrap_or("Media item");
    if decision.body["disposition"] == "withdrawn" {
        record_withdrawal(baseline, notes, item.id(), title, &decision.body);
        return Ok(());
    }
    *decided = true;
    if let Some(task) = item.body["task_id"].as_str().or(fallback) {
        if baseline.get(item.id()).is_none_or(|old| {
            old.task != task || decision_result_changed(&old.decision.body, &decision.body)
        }) {
            notes
                .entry(task.into())
                .or_default()
                .push(line(title, &decision.body));
        }
        baseline.insert(
            item.id().into(),
            Sent {
                task: task.into(),
                decision,
            },
        );
    }
    Ok(())
}
async fn dispatch(
    db: &mut PgConnection,
    project: &str,
    round: &mut media::Record,
    sender: &impl ResultMessage,
    events: &mut Vec<EventDraft>,
    notes: BTreeMap<String, Vec<String>>,
) -> Result<(Vec<Value>, Value), Fault> {
    let mut sends = Vec::with_capacity(notes.len());
    let mut sent_at = Value::Null;
    for (task, lines) in notes {
        let key = ticket_key(db, project, &task, true).await?;
        let body = format!(
            "Media review: {}\nRound: {}\n\n{}",
            round.body["title"].as_str().unwrap_or(""),
            round.id(),
            lines.join("\n")
        );
        let message = sender.append(db, project, &task, &body, events).await?;
        let mut recipients = Vec::new();
        for delivery in array(&message["deliveries"]) {
            let id = string(&delivery["recipient_session_id"])?;
            let display: String = sqlx::query_scalar(
                "SELECT COALESCE(NULLIF(details->>'label',''),id::text) FROM checklist.sessions WHERE id=$1",
            ).bind(id).fetch_one(&mut *db).await?;
            recipients.push(json!({"session_id":id,"display":display}));
        }
        sent_at = message["created_at"].clone();
        sends.push(json!({"task_id":task,"task_key":key,"message_id":message["id"],
            "recipients":recipients,"delivery_state":message["delivery_status"],"item_count":lines.len()}));
        round.body["record_references"]
            .as_array_mut()
            .ok_or(Error::Conflict)?
            .push(json!({"type":"message","id":message["id"],"revision":1}));
    }

    Ok((sends, sent_at))
}
async fn finish(
    db: &mut PgConnection,
    project: &str,
    round: &mut media::Record,
    baseline: BTreeMap<String, Sent>,
    batch: SentBatch,
) -> Result<Value, Fault> {
    let SentBatch {
        sends,
        sent_at,
        unsent,
        changed_only,
        explicit,
    } = batch;
    let mut by_task: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut decision_ids = Vec::new();
    for sent in baseline.into_values() {
        let decision = sent.decision.id().to_owned();
        decision_ids.push(decision.clone());
        by_task.entry(sent.task).or_default().push(decision);
        round.append_reference(&sent.decision)?;
    }
    let mut retained = Vec::with_capacity(by_task.len());
    for (task, decisions) in by_task {
        let key = ticket_key(db, project, &task, false).await?;
        retained.push(json!({"task_id":task,"task_key":key,"decision_ids":decisions}));
    }
    let mut receipt = json!({"at":sent_at,"decision_ids":decision_ids,"sends":retained});
    let mut result = json!({"sends":sends,"unsent_item_count":unsent,
        "changed_only":changed_only,"sent_at":sent_at});
    if explicit == 0 && sends.len() == 1 {
        for key in ["message_id", "recipients", "delivery_state", "item_count"] {
            result[key] = sends[0][key].clone();
        }
        receipt["message_id"] = sends[0]["message_id"].clone();
    }
    round.body["last_result_sent"] = receipt;
    media::replace_head(db, round).await?;
    Ok(result)
}

struct Start {
    items: i64,
    explicit: i64,
    pending: Pending,
    previous_destinations: BTreeSet<String>,
    has_receipt: bool,
}
async fn start(
    db: &mut PgConnection,
    project: &str,
    round: &media::Record,
) -> Result<Start, Fault> {
    let (items, explicit): (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER (WHERE task_id IS NOT NULL)
         FROM checklist.media_records WHERE project_id=$1 AND family='media_item' AND round_id=$2",
    )
    .bind(project)
    .bind(round.id())
    .fetch_one(&mut *db)
    .await?;
    let baseline = previous(db, round).await?;
    let previous_destinations: BTreeSet<_> =
        baseline.values().map(|sent| sent.task.clone()).collect();
    let has_receipt = round.body["last_result_sent"].is_object();
    let notes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let decided = false;
    let pending = Pending {
        baseline,
        notes,
        decided,
    };
    Ok(Start {
        items,
        explicit,
        pending,
        previous_destinations,
        has_receipt,
    })
}
