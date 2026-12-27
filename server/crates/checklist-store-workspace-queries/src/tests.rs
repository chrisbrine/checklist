use crate::{
    MAX_ACTIVITY_ROWS, OVERVIEW_SURFACES, overview_surface, requested_surfaces,
    validate_activity_filter,
};

#[test]
fn overview_surface_selection_matches_native_batch_limits() {
    assert!(overview_surface("overview"));
    assert_eq!(OVERVIEW_SURFACES.len(), 8);
    let all = requested_surfaces("overview", None, None, None, Some("2026-12-26T10:00:00Z"))
        .expect("combined overview");
    assert_eq!(all["project_counts"], 20);
    assert_eq!(all["needs_pickup"], 5);
    assert_eq!(all["recent_reviews"], 12);
    assert_eq!(all["completed_since"], 20);
    assert!(requested_surfaces("overview", None, Some("cur"), None, None).is_err());
    assert!(requested_surfaces("completed_since", None, None, Some(50), None).is_err());
    assert!(
        requested_surfaces(
            "needs_active",
            None,
            None,
            Some(50),
            Some("2026-12-26T10:00:00Z")
        )
        .is_err()
    );
}

#[test]
fn activity_filter_validates_limit_search_and_project_id() {
    let (limit, text) = validate_activity_filter(Some("proj-1"), Some("  ready  "), None).unwrap();
    assert_eq!(limit, MAX_ACTIVITY_ROWS);
    assert_eq!(text, "ready");
    assert!(validate_activity_filter(None, None, Some(0)).is_err());
    assert!(validate_activity_filter(None, None, Some(51)).is_err());
    assert!(validate_activity_filter(None, Some("bad\0text"), Some(10)).is_err());
}
