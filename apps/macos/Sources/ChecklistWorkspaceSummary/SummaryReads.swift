import ChecklistSharedWeb
import Foundation

/// Closed route, query, reply field, cursor, and SSE invalidation contracts for Overview and Project Info.
package enum SummaryReads {
    package static let groupOrder = [
        "project_counts", "needs_pickup", "needs_review", "needs_active",
        "needs_quiet", "needs_recovery", "recent_reviews", "completed_since",
    ]
    package static let workGroups = ["needs_recovery", "needs_quiet", "needs_active"]
    package static let overviewSurfaces: Set<String> = Set(["overview"] + groupOrder)
    package static let requestKinds: Set<String> = ["request", "media"]

    package static let overviewRoutes: [PageRoute] = [
        PageRoute("workspace/overview", query: [
            "surface": .words(overviewSurfaces), "project_id": .project,
            "since": .text(40), "limit": .number(1...50), "cursor": .cursor,
        ], required: ["surface"], fields: groupsFields),
        PageRoute("workspace/overview/summary", query: [
            "project_id": .project, "text": .text(4_000), "limit": .number(1...50), "cursor": .cursor,
        ]),
        PageRoute("projects/{project}/requests/{id}"),
    ]

    package static let projectInfoRoutes: [PageRoute] = [
        PageRoute("projects/{project}", query: ["view": .words(["info"])]),
        PageRoute("projects/{project}/policy"),
        PageRoute("projects/{project}/taxonomy"),
    ]

    /// The names of the groups by their place. The decoder of the page refuses a name in the wrong one, and a new group has no check here.
    static let groupsFields: Set<String> = {
        let group: Set<String> = ["available", "rows", "total", "has_more", "next_cursor", "previous_cursor"]
        let row: Set<String> = [
            "id", "project_id", "ticket_count", "key", "title", "revision", "status_id", "category", "status_name", "readiness",
            "completed_at", "attempt", "task_id", "verdict", "created_at",
        ]
        let attempt: Set<String> = ["phase", "handler", "provider", "state", "last_checkpoint", "waiting_for_resource"]
        return PageRoute.names(group, below: Set(groupOrder).union([""]))
            .union(PageRoute.names(["schema_version", "workspace_version", "surface", "groups"], below: [""]))
            .union(PageRoute.names(Set(groupOrder), below: ["groups"]))
            .union(PageRoute.names(row, below: ["rows"])).union(PageRoute.names(attempt, below: ["attempt"]))
    }()

    package static let overviewFields: Set<String> = [
        "schema_version", "workspace_version", "surface", "groups", "available",
        "project_counts", "needs_pickup", "needs_review", "needs_active",
        "needs_quiet", "needs_recovery", "recent_reviews", "completed_since",
        "rows", "total", "has_more", "next_cursor", "previous_cursor",
        "id", "project_id", "ticket_count", "rows.key", "title", "revision",
        "status_id", "category", "status_name", "readiness", "completed_at",
        "attempt", "attempt.phase", "attempt.handler", "attempt.provider",
        "attempt.last_checkpoint", "state", "waiting_for_resource", "task_id", "verdict", "created_at",
        "tickets_page", "tickets_available", "requests_available", "matched_count",
        "tasks", "tasks.key", "overview_request_count", "overview_requests",
        "overview_snoozed_count", "overview_actionable_count", "project_name", "task_key",
        "status_category", "kind", "priority", "epic_id", "triage_id",
        "planned_assignee", "actual_assignee", "active_progress", "active_progress_truncated",
        "tags", "name", "color", "archived", "updated_at", "order",
        "tasks.trashed", "tasks.status_reason", "tasks.waits_for", "waits_for.key", "tasks.waits_count",
        "tasks.waits_ids", "tasks.request_count", "tasks.file_count", "tasks.entered_at", "tasks.planned_kind",
        "tasks.quiet_after", "tasks.waits_more",
        "source", "source.provider_id", "source.provider_name", "source.short_ref",
        "source.external_key", "source.normalized_state", "source.state_label",
        "source.url", "source.visibility", "source.observed_at", "source.more_count", "source.update_failed",
        "item", "summary", "description", "fields", "answers", "target", "form_identity",
        "protected", "actions", "withheld", "task_title", "command", "files", "file_totals",
        "forms", "answer_total", "form_revision", "target_id", "round_id", "status",
        "purpose", "requester", "blocking", "label", "required", "multiple", "allow_custom",
        "options", "explains_file", "origin", "values", "action", "complete", "explanation",
        "form", "recipients", "recipient_total", "field_id", "text", "choice_ids", "result",
        "custom_text", "display_name", "size", "sha256", "manifest_id", "attachment_id",
        "expected", "reason", "has_folder", "version", "media_type", "kept", "recorded_at",
        "submitted", "earlier_request", "earlier_review", "place",
        "originals", "originals.reference_id", "originals.filename", "originals.candidate",
        "originals.reference", "originals.take", "review", "review.round_title",
        "review.candidates", "review.frame_rate", "review.suggestion",
        "suggestion.disposition", "suggestion.note", "suggestion.source",
        "suggestion.candidate", "suggestion.author",
    ]

    package static let projectInfoFields: Set<String> = [
        "schema_version", "item", "id", "project_id", "selector", "name", "key_prefix",
        "brief", "archived", "revision", "symbol", "origin", "workspace_label",
        "pinned_decisions", "icon", "object_id", "version", "sha256", "required_gates",
        "default_view", "default_view.group_by", "default_view.order_by",
        "overrides", "cleanup", "text", "rules", "routing_preset", "allowed_providers",
        "roles", "role", "providers", "preferred_provider", "review_batch_policy",
        "statuses", "tags", "category", "color", "sort_order", "retired",
    ]

    package static let overviewCursors = ["next_cursor": "cursor", "previous_cursor": "cursor"]

    package static func previewCap(for group: String) -> Int {
        switch group {
        case "project_counts", "completed_since": 20
        case "recent_reviews": 12
        default: 5
        }
    }

    package static func acceptsOverview(_ address: PageAddress, allowed: Set<PageID>) -> Bool {
        if let project = address.project, !allowed.contains(project) { return false }
        if address.path == ["workspace", "overview"] { return acceptsOverviewGroup(address.query) }
        if address.path == ["workspace", "overview", "summary"] {
            return address.query["text"].map { !$0.contains("\0") } ?? true
        }
        return address.path.count == 4 && address.path[0] == "projects"
            && address.path[2] == "requests" && address.project != nil && address.query.isEmpty
    }

    private static func acceptsOverviewGroup(_ query: [String: String]) -> Bool {
        guard let surface = query["surface"], overviewSurfaces.contains(surface) else { return false }
        if surface == "overview", query["limit"] != nil || query["cursor"] != nil { return false }
        if ["overview", "completed_since"].contains(surface), query["since"] == nil { return false }
        if surface != "overview", surface != "completed_since", query["since"] != nil { return false }
        return query["since"].map(validISOInstant) ?? true
    }

    package static func acceptsProjectInfo(_ address: PageAddress, project: PageID) -> Bool {
        guard address.project == project, address.path.first == "projects" else { return false }
        if address.path.count == 2 {
            return address.query["more"] == nil && (address.query["view"] == nil || address.query["view"] == "info")
        }
        return address.path.count == 3 && (address.path[2] == "policy" || address.path[2] == "taxonomy") && address.query.isEmpty
    }

    package static func validISOInstant(_ value: String) -> Bool {
        guard (20...40).contains(value.utf8.count), value.hasSuffix("Z"), value.contains("T") else { return false }
        let allowed = CharacterSet(charactersIn: "0123456789-:T.Z")
        guard value.unicodeScalars.allSatisfy({ allowed.contains($0) }) else { return false }
        return parseISOInstant(value) != nil
    }

    package static func parseISOInstant(_ value: String) -> Date? {
        let formatter = ISO8601DateFormatter()
        func parse(_ options: ISO8601DateFormatter.Options) -> Date? {
            formatter.formatOptions = options
            return formatter.date(from: value)
        }
        return parse([.withInternetDateTime, .withFractionalSeconds]) ?? parse(.withInternetDateTime)
    }

    package static func parseDecimal(_ text: String?) -> UInt64? {
        guard let text, !text.isEmpty, text.utf8.count <= 19,
              text == "0" || text.first != "0", let value = UInt64(text), String(value) == text else { return nil }
        return value
    }

    package static func parsePositiveRevision(_ text: String?) -> UInt64? { parseDecimal(text).flatMap { $0 > 0 ? $0 : nil } }

    package static func isValidSHA256(_ text: String?) -> Bool {
        guard let text, text.utf8.count == 64 else { return false }
        return text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    package static func canonicalJSON(_ object: Any) -> String? {
        (try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes]))
            .map { String(decoding: $0, as: UTF8.self) }
    }

    private static let quietOverview: Set<String> = [
        "agent", "backup", "browser_reader", "conversation", "delivery", "direction",
        "integration", "machine", "message", "orchestrator", "policy", "restore", "session", "workspace",
    ]
    private static let quietInfo: Set<String> = [
        "agent", "attempt", "backup", "batch", "browser_reader", "conversation", "delivery",
        "direction", "epic", "finding", "group", "human_request", "integration", "machine",
        "manifest", "media_item", "media_round", "message", "orchestrator", "relation",
        "request", "restore", "review", "review_request", "session", "task", "ticket", "triage", "workspace",
    ]

    package static func overviewClasses(family: String?, kind: String) -> [String] {
        let key = family ?? kind
        if quietOverview.contains(key) { return [] }
        switch key {
        case "project", "project_settings": return ["projects"]
        case "task", "ticket", "attempt", "checkpoint", "wait", "review", "review_request",
             "manifest", "finding", "attachment", "object", "status", "tag", "taxonomy": return ["tickets"]
        case "triage", "group": return ["triages", "tickets"]
        case "epic": return ["epics", "tickets"]
        case "request", "human_request", "media_round", "media_item": return ["needs_you"]
        default: return ["projects", "tickets", "needs_you"]
        }
    }

    package static func projectInfoClasses(family: String?, kind: String) -> [String] {
        let key = family ?? kind
        if quietInfo.contains(key) { return [] }
        switch key {
        case "project", "project_settings": return ["projects"]
        case "policy": return ["policy"]
        case "status", "tag", "taxonomy": return ["taxonomy"]
        default: return ["projects", "policy", "taxonomy"]
        }
    }
}
