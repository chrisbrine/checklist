use checklist_domain::json_input::decode;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const MAX_PAGE_BYTES: usize = 4 * 1024 * 1024;
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Deserialize, Serialize)]
struct ProjectList {
    projects: Vec<Project>,
}

#[derive(Deserialize, Serialize)]
struct Project {
    id: String,
    name: String,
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

fn response<T: DeserializeOwned>(text: &str) -> Result<T> {
    if text.len() > MAX_PAGE_BYTES {
        return Err("Checklist response exceeds the browser page limit");
    }
    decode::<Envelope<T>>(text.as_bytes())
        .map(|envelope| envelope.data)
        .map_err(|_| "Invalid Checklist read response")
}

pub(super) fn projects(text: &str) -> Result<String> {
    let list: ProjectList = response(text)?;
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
        let body =
            r#"{"data":{"projects":[{"id":"proj-a","name":"Checklist","grant_generation":"3"}]}}"#;
        assert_eq!(
            projects(body).unwrap(),
            r#"{"projects":[{"id":"proj-a","name":"Checklist"}]}"#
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
