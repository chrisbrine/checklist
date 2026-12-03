use super::link_for;
use crate::engine::{
    DECISION, Fault, LINK, Record, array, get, item, media, rule, string, timestamp,
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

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

pub(super) async fn finish(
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
            let kind = finish_follow_up(
                db,
                round,
                FollowUp {
                    manifest,
                    member: &member,
                    decision: &decision,
                    item: &item,
                },
                FinishContext { actor, system_task },
                &mut summary,
            )
            .await?;
            *summary.counts.entry(kind.into()).or_default() += 1;
        }
    }
    Ok(summary)
}

pub(in crate::engine) struct TerminalPage<'a> {
    pub trigger: &'a str,
    pub ordinal: u64,
    pub task: &'a str,
    pub actor: &'a Value,
}

pub(in crate::engine) async fn terminal_finish_page(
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

pub(in crate::engine) async fn terminal_finish(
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

struct FinishContext<'a> {
    actor: &'a Value,
    system_task: Option<&'a str>,
}
struct FollowUp<'a> {
    manifest: &'a Record,
    member: &'a Value,
    decision: &'a Record,
    item: &'a Record,
}
async fn finish_follow_up(
    db: &mut PgConnection,
    round: &mut Record,
    follow: FollowUp<'_>,
    context: FinishContext<'_>,
    summary: &mut FinishSummary,
) -> Result<&'static str, Fault> {
    let FollowUp {
        manifest,
        member,
        decision,
        item,
    } = follow;
    let FinishContext { actor, system_task } = context;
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
            || !array(&round.body["record_references"]).contains(&link.reference())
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
    Ok(kind)
}
