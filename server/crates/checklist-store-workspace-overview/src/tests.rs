use crate::{ICON_SQL, is_overview_kind, summary_ticket_rows};
use checklist_domain::protocol::ReadKind;

#[test]
fn recognizes_overview_kinds_and_exposes_icon_sql() {
    assert!(is_overview_kind(ReadKind::WorkspaceOverview));
    assert!(is_overview_kind(ReadKind::WorkspaceOverviewSummary));
    assert!(!is_overview_kind(ReadKind::WorkspaceActivity));
    assert!(ICON_SQL.contains("representation='icon'"));
    let _bridge = summary_ticket_rows;
}
