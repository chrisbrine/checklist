use super::{PAGE_BYTES, ReadKind, ReadPath, ReadQuery, SMALL_PAGE_BYTES, since_valid};
use crate::browser_selector;

#[test]
fn recognizes_new_workspace_routes_and_keeps_path_allowlist_closed() {
    let cases = [
        ("/v1/workspace/activity", ReadKind::WorkspaceActivity),
        ("/v1/workspace/overview", ReadKind::WorkspaceOverview),
        (
            "/v1/workspace/overview/summary",
            ReadKind::WorkspaceOverviewSummary,
        ),
    ];
    for (path, expected) in cases {
        let recognized = ReadPath::recognize(path).expect(path);
        assert_eq!(recognized.kind, expected);
        assert!(recognized.project.is_none());
    }
    for rejected in [
        "/v1/workspace/activity/",
        "/v1/workspace/overview/other",
        "/v1/workspace/settings",
        "/v1/owner/web/v1/workspace/activity",
    ] {
        assert!(ReadPath::recognize(rejected).is_none(), "{rejected}");
    }
}

#[test]
fn validates_overview_activity_summary_and_view_queries() {
    let project = browser_selector::encode("proj-a").unwrap();
    let ok = [
        (
            ReadKind::WorkspaceActivity,
            Some(format!("project_id={project}&text=done&limit=50&cursor=abc_1")),
        ),
        (
            ReadKind::WorkspaceOverview,
            Some(format!(
                "surface=overview&project_id={project}&since=2026-12-26T10:00:00Z"
            )),
        ),
        (
            ReadKind::WorkspaceOverview,
            Some("surface=completed_since&since=2026-12-26T10:00:00.123Z&limit=50".into()),
        ),
        (
            ReadKind::WorkspaceOverview,
            Some("surface=needs_recovery&limit=50&cursor=cur_1".into()),
        ),
        (
            ReadKind::WorkspaceOverviewSummary,
            Some(format!("project_id={project}&text=bug&limit=25")),
        ),
        (ReadKind::Roster, Some("view=work&include_quiet=true".into())),
        (ReadKind::Agents, Some("view=work&include_ended=false".into())),
        (ReadKind::Project, Some("view=info".into())),
    ];
    for (kind, raw) in ok {
        let query = ReadQuery::parse(kind, raw.as_deref()).expect("valid query");
        if matches!(
            kind,
            ReadKind::WorkspaceActivity
                | ReadKind::WorkspaceOverview
                | ReadKind::WorkspaceOverviewSummary
        ) {
            assert!(!kind.cacheable(&query));
            assert_eq!(kind.byte_limit(&query), PAGE_BYTES);
        }
    }
    let plain_roster = ReadQuery::parse(ReadKind::Roster, None).unwrap();
    assert_eq!(ReadKind::Roster.byte_limit(&plain_roster), SMALL_PAGE_BYTES);
}

#[test]
fn rejects_cross_surface_duplicate_and_malformed_workspace_queries() {
    let bad = [
        (ReadKind::WorkspaceOverview, None),
        (
            ReadKind::WorkspaceOverview,
            Some("surface=overview&limit=10"),
        ),
        (
            ReadKind::WorkspaceOverview,
            Some("surface=overview&cursor=abc"),
        ),
        (ReadKind::WorkspaceOverview, Some("surface=completed_since")),
        (
            ReadKind::WorkspaceOverview,
            Some("surface=needs_active&since=2026-12-26T10:00:00Z"),
        ),
        (
            ReadKind::WorkspaceOverview,
            Some("surface=requests"),
        ),
        (ReadKind::WorkspaceActivity, Some("surface=activity")),
        (ReadKind::WorkspaceActivity, Some("limit=51")),
        (ReadKind::WorkspaceActivity, Some("limit=0")),
        (
            ReadKind::WorkspaceActivity,
            Some("project_id=raw-id"),
        ),
        (
            ReadKind::WorkspaceOverviewSummary,
            Some("text=ok&text=dup"),
        ),
        (ReadKind::Roster, Some("view=info")),
        (ReadKind::Project, Some("view=work")),
        (ReadKind::Project, Some("view=info&more=1")),
    ];
    for (kind, raw) in bad {
        assert!(ReadQuery::parse(kind, raw).is_err(), "{kind:?} {raw:?}");
    }
    assert!(since_valid("2026-12-26T10:54:00Z"));
    assert!(!since_valid("2026-12-26 10:54:00+00"));
    assert!(!since_valid("2026-12-26T10:54:00Z\0"));
}
