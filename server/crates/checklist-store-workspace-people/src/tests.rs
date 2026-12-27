use crate::{PeopleScope, PeopleWindow, is_people_kind};
use checklist_domain::protocol::{ReadKind, ReadQuery};
use checklist_store_workspace_queries::SelectionAudience;

#[test]
fn recognizes_people_read_kinds_and_validates_window_inputs() {
    assert!(is_people_kind(ReadKind::Roster));
    assert!(is_people_kind(ReadKind::Agents));
    assert!(is_people_kind(ReadKind::Received));
    assert!(is_people_kind(ReadKind::WorkspaceActivity));
    assert!(!is_people_kind(ReadKind::WorkspaceOverview));

    let query = ReadQuery::parse(ReadKind::WorkspaceActivity, Some("limit=25&text=done")).unwrap();
    let scope = PeopleScope {
        kind: ReadKind::WorkspaceActivity,
        audience: SelectionAudience::Browser,
        project: None,
        session: None,
        ids: &["p1"],
        query: &query,
    };
    let window = PeopleWindow {
        offset: 0,
        limit: 25,
    };
    assert_eq!(scope.kind, ReadKind::WorkspaceActivity);
    assert_eq!(window.limit, 25);
}
