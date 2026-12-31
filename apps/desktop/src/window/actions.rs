use super::registry::Route;
use anyhow::{Result, ensure};
#[derive(Clone, PartialEq)]
pub enum Action {
    New,
    Reopen,
    Capture,
    Clipboard,
    Lifecycle(bool),
    #[cfg(checklist_mac_bundle)]
    Activated,
    #[cfg(checklist_mac_bundle)]
    Occlusion(bool),
    Connection(Option<crate::recovery::Issue>),
    Close,
    Show,
    Quit,
    FinishQuit,
    Notify(checklist_desktop_core::NotificationRequest, bool),
    Alert(String, String, bool),
}

impl Action {
    pub(super) fn destination(self, mut route: Route, allowed: impl Fn(&str) -> bool) -> Route {
        if let Action::Alert(project, task, request) = self
            && allowed(&project)
        {
            if request {
                route.insert("surface".into(), "inbox".into());
                route.insert("inbox_project".into(), project);
                route.insert("request".into(), task);
            } else {
                route.insert("project".into(), project);
                route.insert("ticket".into(), task);
            }
        }
        route
    }
}

#[derive(Default)]
pub struct Actions {
    pub(super) route: Route,
    pub(super) action: Option<Action>,
}

impl Actions {
    pub fn receive(&mut self, value: &str) -> Result<()> {
        self.action = Some(match value {
            "new" => Action::New,
            "reopen" => Action::Reopen,
            "capture" => Action::Capture,
            "close" => Action::Close,
            "show" => Action::Show,
            "quit" => Action::Quit,
            "finish-quit" => Action::FinishQuit,
            _ => {
                let raw = value
                    .strip_prefix("route:")
                    .ok_or_else(|| anyhow::anyhow!("invalid window action"))?;
                ensure!(raw.len() <= 8192, "navigation too large");
                let route: Route = serde_json::from_str(raw)?;
                ensure!(
                    route.keys().all(|key| matches!(
                        key.as_str(),
                        "surface"
                            | "project"
                            | "tab"
                            | "round"
                            | "item"
                            | "view"
                            | "group"
                            | "order"
                            | "status"
                            | "source_provider"
                            | "external_state"
                            | "archived"
                            | "inbox_status"
                            | "inbox_project"
                    )),
                    "invalid navigation"
                );
                self.route = route;
                return Ok(());
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_click_rechecks_project_and_disambiguates_ticket_from_request() {
        let click = |request| Action::Alert("p".into(), "same".into(), request);
        let ticket = click(false).destination(Route::new(), |id| id == "p");
        let request = click(true).destination(Route::new(), |id| id == "p");
        assert_eq!(ticket["project"], "p");
        assert_eq!(ticket["ticket"], "same");
        assert_eq!(request["inbox_project"], "p");
        assert_eq!(request["request"], "same");
        assert!(click(true).destination(Route::new(), |_| false).is_empty());
    }

    #[test]
    fn views_keep_separate_routes_and_reject_unknown_fields() {
        let mut first = Actions::default();
        let mut second = Actions::default();
        first
            .receive(r#"route:{"project":"a","tab":"epics"}"#)
            .unwrap();
        second
            .receive(r#"route:{"project":"b","tab":"tickets"}"#)
            .unwrap();
        assert!(first.receive(r#"route:{"secret":"private"}"#).is_err());
        assert!(first.receive(r#"route:{"project":42}"#).is_err());
        assert_eq!(first.route["project"], "a");
        assert_eq!(second.route["project"], "b");
        assert!(first.receive("close-all").is_err());
        first.receive("reopen").unwrap();
        assert!(matches!(first.action, Some(Action::Reopen)));
        assert!(second.action.is_none());
    }
}
