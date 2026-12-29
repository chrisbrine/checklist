use checklist_domain::{
    browser_write::BrowserAction,
    json_input::decode,
    protocol::{MAX_PROJECTS, cursor_valid},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeSet;

const MAX_PAGE_BYTES: usize = 4 * 1024 * 1024;
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Deserialize)]
struct Bootstrap {
    data: ProjectList,
    events_covered: bool,
    event_cursor: Option<String>,
    #[serde(default)]
    has_integrations: bool,
}

/// One page of the reader's projects. A reader with many projects (up to
/// `MAX_PROJECTS`) gets further pages from `GET /v1/projects?cursor=` (CL-592).
#[derive(Deserialize, Serialize)]
struct ProjectList {
    projects: Vec<Project>,
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    next_cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Project {
    id: String,
    selector: String,
    name: String,
    tickets_readable: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "archive_flag"
    )]
    archived: Option<bool>,
    #[serde(default)]
    writable_actions: Vec<BrowserAction>,
}

// Earlier project lists omit this flag. A supplied value must be a boolean.
fn archive_flag<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<bool>, D::Error> {
    bool::deserialize(input).map(Some)
}

#[derive(Deserialize, Serialize)]
struct TicketPage {
    tasks: Vec<Ticket>,
    has_more: bool,
    next_cursor: Option<String>,
    previous_cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Ticket {
    id: String,
    project_id: String,
    key: String,
    title: String,
    status_name: Option<String>,
}

fn bounded<T: DeserializeOwned>(text: &str) -> Result<T> {
    if text.len() > MAX_PAGE_BYTES {
        return Err("Checklist response exceeds the browser page limit");
    }
    decode(text.as_bytes()).map_err(|_| "Invalid Checklist read response")
}

fn response<T: DeserializeOwned>(text: &str) -> Result<T> {
    bounded::<Envelope<T>>(text).map(|envelope| envelope.data)
}

fn validate_projects(list: &ProjectList) -> Result<()> {
    let continued = match &list.next_cursor {
        Some(cursor) => list.has_more && !list.projects.is_empty() && cursor_valid(cursor),
        None => !list.has_more,
    };
    if !continued {
        return Err("Invalid Checklist project page");
    }
    let mut seen = BTreeSet::new();
    if list.projects.len() > MAX_PROJECTS
        || !list.projects.iter().all(|project| seen.insert(&project.id))
    {
        return Err("Invalid Checklist project list");
    }
    for project in &list.projects {
        if project
            .writable_actions
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        {
            return Err("Invalid Checklist owner actions");
        }
        if checklist_domain::browser_selector::encode(&project.id).as_deref()
            != Some(project.selector.as_str())
        {
            return Err("Invalid Checklist project selector");
        }
    }
    Ok(())
}

pub(super) fn bootstrap(text: &str) -> Result<String> {
    let snapshot: Bootstrap = bounded(text)?;
    validate_projects(&snapshot.data)?;
    let cursor = match (snapshot.events_covered, snapshot.event_cursor) {
        (true, Some(cursor))
            if (1..=4096).contains(&cursor.len())
                && cursor
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) =>
        {
            Some(cursor)
        }
        (false, None) => None,
        _ => return Err("Invalid Checklist event cursor"),
    };
    serde_json::to_string(&serde_json::json!({
        "projects": snapshot.data.projects,
        "has_more": snapshot.data.has_more,
        "next_cursor": snapshot.data.next_cursor,
        "events_covered": snapshot.events_covered,
        "event_cursor": cursor,
        "has_integrations": snapshot.has_integrations,
    }))
    .map_err(|_| "Invalid Checklist workspace bootstrap")
}

pub(super) fn projects(text: &str) -> Result<String> {
    let list: ProjectList = response(text)?;
    validate_projects(&list)?;
    serde_json::to_string(&list).map_err(|_| "Invalid Checklist projects")
}

pub(super) fn tickets(text: &str, project_id: &str) -> Result<String> {
    let page: TicketPage = response(text)?;
    if project_id.is_empty()
        || page
            .tasks
            .iter()
            .any(|ticket| ticket.project_id != project_id)
    {
        return Err("Checklist tickets are outside the selected project");
    }
    if page.has_more && page.next_cursor.as_deref().is_none_or(str::is_empty) {
        return Err("Checklist ticket page is missing its next cursor");
    }
    serde_json::to_string(&page).map_err(|_| "Invalid Checklist tickets")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_returns_display_fields_from_the_http_envelope() {
        let selector = checklist_domain::browser_selector::encode("proj.a").unwrap();
        let body = format!(
            r#"{{"data":{{"projects":[{{"id":"proj.a","selector":"{selector}","name":"Checklist","tickets_readable":true,"grant_generation":"3"}}]}}}}"#
        );
        assert_eq!(
            projects(&body).unwrap(),
            format!(
                r#"{{"projects":[{{"id":"proj.a","selector":"{selector}","name":"Checklist","tickets_readable":true,"writable_actions":[]}}],"has_more":false,"next_cursor":null}}"#
            )
        );
        assert!(
            projects(
                r#"{"data":{"projects":[{"id":"proj.a","selector":"p1_00","name":"Checklist","tickets_readable":true}]}}"#
            )
            .is_err()
        );
    }

    fn assert_archive_state(decode: fn(&str) -> Result<String>, mut check: serde_json::Value) {
        use serde_json::{Value, json};
        let first: Value = serde_json::from_str(&decode(&check.to_string()).unwrap()).unwrap();
        assert!(first["projects"][0].get("archived").is_none());
        for flag in [true, false] {
            check["data"]["projects"][0]["archived"] = json!(flag);
            let page: Value = serde_json::from_str(&decode(&check.to_string()).unwrap()).unwrap();
            assert_eq!(page["projects"][0]["archived"], flag);
            assert_eq!(page["projects"][0]["writable_actions"], json!([]));
        }
    }

    #[test]
    fn optional_archive_state_survives_bootstrap_and_project_refresh() {
        use serde_json::{Value, json};
        let mut reply = json!({
            "data":{"projects":[{"id":"p","selector":"p1_70","name":"Demo","tickets_readable":true}]},
            "events_covered":true,"event_cursor":"view_1"
        });
        for decode in [projects, bootstrap] {
            assert_archive_state(decode, reply.clone());
        }
        for invalid in [Value::Null, json!("false"), json!(1)] {
            reply["data"]["projects"][0]["archived"] = invalid;
            assert!(projects(&reply.to_string()).is_err());
            assert!(bootstrap(&reply.to_string()).is_err());
        }
    }

    #[test]
    fn writable_actions_are_closed_and_preserved_in_both_projections() {
        let project = serde_json::json!({
            "id":"proj-a","selector":checklist_domain::browser_selector::encode("proj-a").unwrap(),
            "name":"Checklist","tickets_readable":true,
            "writable_actions":["human_request_answer","message_send"]
        });
        let mut body = serde_json::json!({
            "data":{"projects":[project]},"events_covered":false,"event_cursor":null
        });
        for decode in [projects, bootstrap] {
            let decoded: serde_json::Value =
                serde_json::from_str(&decode(&body.to_string()).unwrap()).unwrap();
            assert_eq!(
                decoded["projects"][0]["writable_actions"],
                body["data"]["projects"][0]["writable_actions"]
            );
        }
        body["data"]["projects"][0]["writable_actions"] = serde_json::json!(["task_create"]);
        assert!(projects(&body.to_string()).is_err());
        assert!(bootstrap(&body.to_string()).is_err());
    }

    #[test]
    fn bootstrap_preserves_only_the_projects_and_covered_frontier() {
        let selector = checklist_domain::browser_selector::encode("proj-a").unwrap();
        let body = format!(
            r#"{{"data":{{"projects":[{{"id":"proj-a","selector":"{selector}","name":"Checklist","tickets_readable":true,"revision":"3"}}]}},"events_covered":true,"event_cursor":"closed_cursor"}}"#
        );
        let parsed: serde_json::Value = serde_json::from_str(&bootstrap(&body).unwrap()).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({
                "projects": [{"id":"proj-a", "selector": selector, "name":"Checklist", "tickets_readable": true, "writable_actions": []}],
                "has_more": false,
                "next_cursor": null,
                "events_covered": true,
                "event_cursor": "closed_cursor",
                "has_integrations": false,
            })
        );
        let partial = format!(
            r#"{{"data":{{"projects":[{{"id":"proj-a","selector":"{selector}","name":"Checklist","tickets_readable":false}}]}},"events_covered":false,"event_cursor":null,"has_integrations":true}}"#
        );
        let parsed_partial: serde_json::Value =
            serde_json::from_str(&bootstrap(&partial).unwrap()).unwrap();
        assert_eq!(
            parsed_partial,
            serde_json::json!({
                "projects": [{"id":"proj-a", "selector": selector, "name":"Checklist", "tickets_readable": false, "writable_actions": []}],
                "has_more": false,
                "next_cursor": null,
                "events_covered": false,
                "event_cursor": null,
                "has_integrations": true,
            })
        );
        assert!(
            bootstrap(
                r#"{"data":{"projects":[]},"events_covered":false,"has_integrations":"yes"}"#
            )
            .is_err()
        );
        assert!(bootstrap(r#"{"data":{"projects":[]},"events_covered":true}"#).is_err());
        assert!(
            bootstrap(
                r#"{"data":{"projects":[]},"events_covered":false,"event_cursor":"unexpected"}"#
            )
            .is_err()
        );
        assert!(
            bootstrap(
                r#"{"data":{"projects":[]},"events_covered":true,"event_cursor":"bad cursor"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn ticket_page_preserves_cursor_and_rejects_cross_project_data() {
        let body = r#"{"data":{"tasks":[{"id":"ticket-a","project_id":"proj-a","key":"CL-1","title":"Work","status_name":"Ready"}],"has_more":true,"next_cursor":"opaque"}}"#;
        let page: TicketPage = serde_json::from_str(&tickets(body, "proj-a").unwrap()).unwrap();
        assert_eq!(page.next_cursor.as_deref(), Some("opaque"));
        assert_eq!(page.tasks[0].key, "CL-1");
        assert!(tickets(body, "proj-b").is_err());
        assert!(tickets(r#"{"data":{"tasks":[],"has_more":true}}"#, "proj-a").is_err());
    }

    fn many(count: usize, id_bytes: usize) -> Vec<serde_json::Value> {
        (0..count)
            .map(|n| {
                let id = format!("{n:04}{}", "p".repeat(id_bytes - 4));
                let selector = checklist_domain::browser_selector::encode(&id).unwrap();
                serde_json::json!({"id":id,"selector":selector,"name":"\u{1F4CB}".repeat(256),
                    "tickets_readable":true,"writable_actions":["human_request_answer","message_send"]})
            })
            .collect()
    }

    /// CL-592: a reader with more than 32 projects, up to `MAX_PROJECTS`,
    /// decodes its project list and bootstrap; UUID-sized pages fit one page.
    #[test]
    fn more_than_32_projects_decode_up_to_the_authorization_ceiling() {
        for count in [33, MAX_PROJECTS] {
            let rows = many(count, 36);
            let body =
                serde_json::json!({"data":{"projects":rows,"has_more":false,"next_cursor":null}});
            assert!(body.to_string().len() <= MAX_PAGE_BYTES);
            let listed: serde_json::Value =
                serde_json::from_str(&projects(&body.to_string()).unwrap()).unwrap();
            assert_eq!(listed["projects"].as_array().unwrap().len(), count);
            let boot = serde_json::json!({"data":{"projects":many(count, 36)},
                "events_covered":true,"event_cursor":"c".repeat(4096)});
            let booted: serde_json::Value =
                serde_json::from_str(&bootstrap(&boot.to_string()).unwrap()).unwrap();
            assert_eq!(booted["projects"].as_array().unwrap().len(), count);
        }
        let over = serde_json::json!({"data":{"projects":many(MAX_PROJECTS + 1, 36)}});
        assert!(projects(&over.to_string()).is_err());
    }

    /// A continued page carries its cursor to both projections; inconsistent
    /// paging and duplicate projects refuse.
    #[test]
    fn project_pages_carry_a_consistent_continuation_cursor() {
        let rows = many(2, 512);
        let page = |more: bool, cursor: serde_json::Value| {
            serde_json::json!({"data":{"projects":rows,"has_more":more,"next_cursor":cursor},
                "events_covered":false,"event_cursor":null})
            .to_string()
        };
        for decode in [projects, bootstrap] {
            let decoded: serde_json::Value =
                serde_json::from_str(&decode(&page(true, "next_page".into())).unwrap()).unwrap();
            assert_eq!(decoded["has_more"], true);
            assert_eq!(decoded["next_cursor"], "next_page");
            let invalid = [
                page(true, serde_json::Value::Null),
                page(false, "next_page".into()),
                page(true, "bad cursor".into()),
            ];
            assert!(invalid.iter().all(|body| decode(body).is_err()));
        }
        let empty = r#"{"data":{"projects":[],"has_more":true,"next_cursor":"next_page"}}"#;
        assert!(projects(empty).is_err());
        let duplicate = serde_json::json!({"data":{"projects":[&rows[0], &rows[0]]}});
        assert!(projects(&duplicate.to_string()).is_err());
    }

    #[test]
    fn invalid_and_over_budget_responses_refuse() {
        assert!(projects(r#"{"error":{"code":"FORBIDDEN"}}"#).is_err());
        assert!(projects(&" ".repeat(MAX_PAGE_BYTES + 1)).is_err());
    }
}
