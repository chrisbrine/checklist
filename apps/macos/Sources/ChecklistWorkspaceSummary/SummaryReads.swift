import ChecklistSharedWeb
import Foundation

/// Closed route, query, reply field, cursor, and SSE invalidation contracts for Overview and Project Info.
/// Depends solely on `ChecklistSharedWeb` (no WebKit, signing, owner, or transport modules).
package enum SummaryReads {
    package static let overviewSurfaces: Set<String> = [
        "overview", "project_counts", "needs_pickup", "needs_review", "needs_active",
        "needs_quiet", "needs_recovery", "recent_reviews", "completed_since",
    ]

    package static let overviewRoutes: [PageRoute] = [
        PageRoute(
            "workspace/overview",
            query: [
                "surface": .words(overviewSurfaces),
                "project_id": .project,
                "since": .text(40),
                "limit": .number(1...50),
                "cursor": .cursor,
            ],
            required: ["surface"]
        ),
        PageRoute(
            "workspace/overview/summary",
            query: [
                "project_id": .project,
                "text": .text(4_000),
                "limit": .number(1...50),
                "cursor": .cursor,
            ]
        ),
        PageRoute("projects/{project}/requests/{id}"),
    ]

    package static let projectInfoRoutes: [PageRoute] = [
        PageRoute("projects/{project}", query: ["view": .words(["info"])]),
        PageRoute("projects/{project}/policy"),
        PageRoute("projects/{project}/taxonomy"),
    ]

    package static let overviewFields: Set<String> = [
        "schema_version", "workspace_version", "surface", "groups", "project_id",
        "total", "rows", "has_more", "next_cursor", "previous_cursor", "available",
        "project_counts", "needs_pickup", "needs_review", "needs_active",
        "needs_quiet", "needs_recovery", "recent_reviews", "completed_since",
        "tickets", "requests", "item", "summary", "description", "fields",
        "id", "key", "title", "name", "status", "status_name", "status_category",
        "readiness", "kind", "verdict", "severity", "reason", "updated_at",
        "completed_at", "created_at", "open_count", "active_count", "review_count",
        "blocked_count", "done_count", "waiting_for_resource", "active_progress",
        "active_progress_truncated", "revision", "form_revision", "blocking",
        "task_id", "target_id", "round_id",
    ]

    package static let projectInfoFields: Set<String> = [
        "schema_version", "item", "id", "project_id", "selector", "name",
        "key_prefix", "brief", "archived", "revision", "symbol", "origin",
        "workspace_label", "pinned_decisions", "icon", "object_id", "version",
        "sha256", "required_gates", "overrides", "cleanup",
        "text", "rules", "routing_preset", "allowed_providers", "roles",
        "role", "providers", "preferred_provider", "review_batch_policy",
        "statuses", "tags", "category", "color", "sort_order", "retired",
        "title", "summary",
    ]

    package static let overviewCursors: [String: String] = [
        "next_cursor": "cursor",
        "previous_cursor": "cursor",
    ]

    /// Validates query cross-rules that `PageRoute` alone cannot express (such as ISO `since` bounds).
    package static func acceptsOverview(_ address: PageAddress) -> Bool {
        guard address.path == ["workspace", "overview"] else { return true }
        return acceptsOverviewQuery(address.query)
    }

    private static func acceptsOverviewQuery(_ query: [String: String]) -> Bool {
        guard let surface = query["surface"], overviewSurfaces.contains(surface) else { return false }
        let isAll = surface == "overview"
        let isDigest = surface == "completed_since"
        if isAll && (query["limit"] != nil || query["cursor"] != nil) { return false }
        if isDigest != (query["since"] != nil) && !isAll { return false }
        if let since = query["since"], !validISOInstant(since) { return false }
        return true
    }

    static func surfaceCapabilities(for requests: [String: PageRequestRule]) -> [String] {
        Set(requests.keys).union(["chrome", "native_page"]).sorted()
    }

    package static func acceptsProjectInfo(_ address: PageAddress, project: PageID) -> Bool {
        guard address.project == project else { return false }
        if address.path.count == 2, address.query["view"] != nil, address.query["more"] != nil { return false }
        return true
    }

    package static func validISOInstant(_ value: String) -> Bool {
        guard (20...40).contains(value.utf8.count), value.hasSuffix("Z"), value.contains("T") else { return false }
        let allowed = CharacterSet(charactersIn: "0123456789-:T.Z")
        guard value.unicodeScalars.allSatisfy({ allowed.contains($0) }) else { return false }
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if formatter.date(from: value) != nil { return true }
        formatter.formatOptions = [.withInternetDateTime]
        return formatter.date(from: value) != nil
    }

    package static func overviewClasses(family: String?, kind: String) -> [String] {
        switch family ?? kind {
        case "project": ["projects"]
        case "task", "ticket", "attempt", "review", "review_request", "manifest", "finding": ["tickets"]
        case "triage", "group": ["triages", "tickets"]
        case "epic": ["epics", "tickets"]
        case "request", "human_request", "media_round", "media_item": ["needs_you"]
        default: []
        }
    }

    package static func projectInfoClasses(family: String?, kind: String) -> [String] {
        switch family ?? kind {
        case "project": ["projects"]
        case "policy": ["policy"]
        case "status", "tag", "taxonomy": ["taxonomy"]
        default: []
        }
    }
}
