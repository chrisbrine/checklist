use checklist_domain::{browser_write::BrowserAction, json_input::decode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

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
}

#[derive(Deserialize, Serialize)]
struct ProjectList {
    projects: Vec<Project>,
}

#[derive(Deserialize, Serialize)]
struct Project {
    id: String,
    selector: String,
    name: String,
    tickets_readable: bool,
    #[serde(default)]
    writable_actions: Vec<BrowserAction>,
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

fn validate_projects(projects: &[Project]) -> Result<()> {
    for project in projects {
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
    validate_projects(&snapshot.data.projects)?;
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
        "events_covered": snapshot.events_covered,
        "event_cursor": cursor,
    }))
    .map_err(|_| "Invalid Checklist workspace bootstrap")
}

pub(super) fn projects(text: &str) -> Result<String> {
    let list: ProjectList = response(text)?;
    validate_projects(&list.projects)?;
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
                r#"{{"projects":[{{"id":"proj.a","selector":"{selector}","name":"Checklist","tickets_readable":true,"writable_actions":[]}}]}}"#
            )
        );
        assert!(
            projects(
                r#"{"data":{"projects":[{"id":"proj.a","selector":"p1_00","name":"Checklist","tickets_readable":true}]}}"#
            )
            .is_err()
        );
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
                "events_covered": true,
                "event_cursor": "closed_cursor",
            })
        );
        let partial = format!(
            r#"{{"data":{{"projects":[{{"id":"proj-a","selector":"{selector}","name":"Checklist","tickets_readable":false}}]}},"events_covered":false,"event_cursor":null}}"#
        );
        let parsed_partial: serde_json::Value =
            serde_json::from_str(&bootstrap(&partial).unwrap()).unwrap();
        assert_eq!(
            parsed_partial,
            serde_json::json!({
                "projects": [{"id":"proj-a", "selector": selector, "name":"Checklist", "tickets_readable": false, "writable_actions": []}],
                "events_covered": false,
                "event_cursor": null,
            })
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

    #[test]
    fn invalid_and_over_budget_responses_refuse() {
        assert!(projects(r#"{"error":{"code":"FORBIDDEN"}}"#).is_err());
        assert!(projects(&" ".repeat(MAX_PAGE_BYTES + 1)).is_err());
    }
}
