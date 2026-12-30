// One observer per resident application. Never trust a page to supply a new
// request's text or destination. Refresh the owner projection after changes.
use super::{Action, dispatch};
use crate::{events, runtime::Shared};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_desktop_core::{DesktopTransport, NotificationRequest};
use serde_json::Value;
use std::{collections::BTreeSet, time::Duration};
use tokio::{sync::mpsc, time::sleep};

const REQUESTS: &str = "/v1/workspace?surface=requests&owner_inbox_status=open&limit=50";
const FILTER: &str = r#"{"view":{"group_by":"status","order_by":"manual","planned_assignee":"human","status_filter":"all","surface":"tickets","tag_filter":"all"}}"#;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Target {
    project: String,
    id: String,
    request: bool,
}

impl Target {
    fn parse(row: &Value, request: bool) -> Option<Self> {
        if request && (row["status"] != "open" || row["kind"] != "request") {
            return None;
        }
        if !request && closed(row) {
            return None;
        }
        let project = row["project_id"].as_str()?;
        let id = row["id"].as_str()?;
        if ![project, id].iter().all(|s| (1..=512).contains(&s.len())) {
            return None;
        }
        Some(Self {
            project: project.into(),
            id: id.into(),
            request,
        })
    }

    fn notice(&self) -> NotificationRequest {
        let body = if self.request {
            "A request needs your attention."
        } else {
            "A ticket was assigned to you."
        };
        NotificationRequest {
            title: "Checklist".into(),
            body: body.into(),
            project_id: Some(self.project.clone()),
            task_id: Some(self.id.clone()),
        }
    }
}

fn closed(row: &Value) -> bool {
    row["archived"] == true
        || row["trashed"] == true
        || matches!(
            row["status_category"].as_str(),
            Some("done" | "completed" | "canceled" | "cancelled")
        )
}

async fn pages(transport: &DesktopTransport, request: bool) -> Result<BTreeSet<Target>> {
    let path = if request {
        REQUESTS.to_owned()
    } else {
        format!(
            "/v1/tickets?filter={}&limit=25",
            URL_SAFE_NO_PAD.encode(FILTER)
        )
    };
    let (name, field) = if request {
        ("owner_inbox", "rows")
    } else {
        ("tickets_page", "tasks")
    };
    let mut targets = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut url = path.clone();
    loop {
        let reply = transport.read(&url, None).await?;
        ensure!(reply.status == 200, "alert projection refused");
        let body: Value =
            serde_json::from_str(reply.body.as_deref().context("missing alert page")?)?;
        let page = &body["data"][name];
        let rows = page[field].as_array().context("missing alert rows")?;
        targets.extend(rows.iter().filter_map(|row| Target::parse(row, request)));
        let Some(cursor) = page["next_cursor"].as_str() else {
            return Ok(targets);
        };
        ensure!(
            seen.len() < 512 && seen.insert(cursor.to_owned()),
            "invalid alert cursor"
        );
        let query = reqwest::Url::parse_with_params("https://localhost/", [("cursor", cursor)])?;
        url = format!("{path}&{}", query.query().context("missing cursor")?);
    }
}

pub async fn verify(transport: &DesktopTransport) -> Result<()> {
    pages(transport, true).await.context("request alerts")?;
    pages(transport, false).await.context("ticket alerts")?;
    Ok(())
}

pub fn start(shared: Shared) {
    let (changed, mut rx) = mpsc::channel(1);
    tokio::spawn(observe(shared.clone(), changed));
    tokio::spawn(async move {
        let mut previous = None;
        let mut link = shared.link.subscribe();
        loop {
            if !crate::runtime::recovery::online(&mut link).await {
                return;
            }
            let transport = shared.current.borrow().clone();
            if let Ok((mut next, tickets)) =
                tokio::try_join!(pages(&transport, true), pages(&transport, false))
            {
                next.extend(tickets);
                if let Some(before) = previous.as_ref() {
                    for target in next.difference(before) {
                        dispatch(Action::Notify(target.notice(), target.request));
                    }
                }
                previous = Some(next);
            }
            if rx.recv().await.is_none() {
                return;
            }
            sleep(Duration::from_millis(350)).await;
        }
    });
}

async fn observe(shared: Shared, changed: mpsc::Sender<()>) {
    let mut current = shared.current.subscribe();
    let mut cursor = None;
    let mut link = shared.link.subscribe();
    loop {
        if !crate::runtime::recovery::online(&mut link).await {
            return;
        }
        let transport = current.borrow_and_update().clone();
        let follow = events::follow(transport, &mut cursor, |frame| {
            if matches!(frame.event.as_str(), "change" | "reset" | "ready") {
                let _ = changed.try_send(());
            }
            !changed.is_closed()
        });
        tokio::pin!(follow);
        loop {
            tokio::select! {
                outcome = &mut follow => {
                    if outcome == events::Outcome::Revoked {
                        shared.interrupt(crate::recovery::Issue::Access);
                        break;
                    }
                    sleep(Duration::from_secs(3)).await;
                    break;
                },
                _ = current.changed() => break,
                _ = link.changed() => break,
                _ = sleep(Duration::from_secs(20)) => { drop(shared.access().await); }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_and_ticket_destinations_are_distinct_and_require_current_rows() {
        let mut row = json!({"project_id":"a","id":"one","kind":"request","status":"open"});
        let request = Target::parse(&row, true).unwrap();
        let ticket = Target::parse(&row, false).unwrap();
        assert_ne!(request, ticket);
        assert_eq!(request.notice().project_id.as_deref(), Some("a"));
        row["status"] = json!("answered");
        row["archived"] = json!(true);
        assert!(Target::parse(&row, true).is_none());
        assert!(Target::parse(&row, false).is_none());
    }
}
