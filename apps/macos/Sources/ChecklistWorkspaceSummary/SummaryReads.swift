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

    /// Each kind of answer has its own names. The decoder of the page refuses a name in the wrong place, also one that is right elsewhere.
    package static let overviewRoutes: [PageRoute] = {
        let page: [String: PageRule] = ["project_id": .project, "limit": .number(1...50), "cursor": .cursor]
        func groups(_ surfaces: Set<String>, _ fields: Set<String>) -> PageRoute {
            let query: [String: PageRule] = ["surface": .words(surfaces), "since": .text(40)]
            return PageRoute("workspace/overview", query: page.merging(query) { $1 }, required: ["surface"], fields: fields)
        }
        return [
            groups(["overview"], previewFields),
            groups(Set(groupOrder).subtracting(["project_counts", "recent_reviews"]), focusedFields(ticketRow)),
            groups(["project_counts"], focusedFields(countRow)),
            groups(["recent_reviews"], focusedFields(reviewRow)),
            PageRoute("workspace/overview/summary", query: page.merging(["text": .text(4_000)]) { $1 }, fields: summaryFields),
            PageRoute("projects/{project}/requests/{id}", fields: requestFields),
        ]
    }()

    package static let projectInfoRoutes: [PageRoute] = [
        PageRoute("projects/{project}", query: ["view": .words(["info"])], fields: infoFields),
        PageRoute("projects/{project}/policy", fields: policyFields),
        PageRoute("projects/{project}/taxonomy", fields: taxonomyFields),
    ]

    private static let groupPage: Set<String> = ["available", "rows", "total", "has_more", "next_cursor", "previous_cursor"]
    private static let countRow: Set<String> = ["id", "project_id", "ticket_count"]
    private static let reviewRow: Set<String> = ["project_id", "id", "task_id", "key", "title", "verdict", "created_at"]
    private static let ticketRow: Set<String> = [
        "project_id", "id", "key", "title", "revision", "status_id", "category", "status_name", "readiness", "completed_at", "attempt",
    ]
    private static let attempt = PageRoute.names(["phase", "handler", "provider", "state", "last_checkpoint", "waiting_for_resource"], below: ["attempt"])
    private static let answer: Set<String> = ["schema_version", "workspace_version", "surface"]

    /// One group with all its rows.
    private static func focusedFields(_ row: Set<String>) -> Set<String> {
        PageRoute.names(answer.union(groupPage), below: [""]).union(PageRoute.names(row, below: ["rows"])).union(row.contains("attempt") ? attempt : [])
    }

    /// The first rows of every group.
    static let previewFields: Set<String> = {
        let rows = groupOrder.map { name in
            PageRoute.names(name == "project_counts" ? countRow : name == "recent_reviews" ? reviewRow : ticketRow, below: [name + ".rows"])
        }
        return rows.reduce(attempt, { $0.union($1) }).union(PageRoute.names(answer.union(["groups"]), below: [""]))
            .union(PageRoute.names(Set(groupOrder), below: ["groups"])).union(PageRoute.names(groupPage, below: Set(groupOrder)))
    }()

    static let summaryFields: Set<String> = PageRoute.names(["schema_version", "tickets_page"], below: [""])
        .union(PageRoute.names([
            "tickets_available", "requests_available", "matched_count", "tasks", "overview_request_count", "overview_requests",
            "overview_snoozed_count", "overview_actionable_count", "previous_cursor", "next_cursor", "has_more",
        ], below: ["tickets_page"]))
        .union(PageRoute.names(["project_id", "id", "kind", "title", "state", "project_name", "task_key"], below: ["overview_requests"]))
        .union(PageRoute.names([
            "id", "project_id", "key", "title", "revision", "status_id", "status_name", "status_category", "kind", "readiness", "priority",
            "epic_id", "triage_id", "planned_assignee", "actual_assignee", "waiting_for_resource", "active_progress",
            "active_progress_truncated", "tags", "archived", "updated_at", "order", "source", "trashed", "status_reason", "waits_for",
            "waits_count", "waits_ids", "waits_more", "request_count", "file_count", "entered_at", "created_at", "planned_kind", "quiet_after",
        ], below: ["tasks"]))
        .union(PageRoute.names(["id", "name", "color"], below: ["tags"]))
        .union(PageRoute.names(["id", "project_id", "key", "title", "status_name", "status_category"], below: ["waits_for"]))
        .union(PageRoute.names([
            "provider_id", "provider_name", "category", "short_ref", "external_key", "normalized_state", "state_label", "url", "visibility",
            "observed_at", "more_count", "update_failed",
        ], below: ["source"]))

    /// The request that the page shows beside the list. Its decoder passes over a name that it does not know.
    static let requestFields: Set<String> = [
        "schema_version", "item", "summary", "id", "project_id", "task_id", "revision", "form_revision", "kind", "target_id", "round_id",
        "title", "status", "blocking", "created_at", "purpose", "task_key", "requester",
        "description", "fields", "answers", "target", "form_identity", "protected", "actions", "withheld", "task_title", "command", "files",
        "file_totals", "forms", "answer_total", "label", "required", "multiple", "allow_custom", "options", "explains_file", "origin",
        "values", "action", "complete", "explanation", "form", "recipients", "recipient_total", "field_id", "text", "choice_ids", "result",
        "custom_text", "display_name", "size", "sha256", "manifest_id", "attachment_id", "expected", "reason", "has_folder", "version",
        "media_type", "kept", "recorded_at", "submitted", "earlier_request", "earlier_review", "place", "state", "name",
        "originals", "originals.reference_id", "originals.filename", "originals.candidate", "originals.reference", "originals.take",
        "review", "review.round_title", "review.candidates", "review.frame_rate", "review.suggestion", "suggestion.disposition",
        "suggestion.note", "suggestion.source", "suggestion.candidate", "suggestion.author",
    ]

    static let infoFields: Set<String> = PageRoute.names(["schema_version", "item"], below: [""])
        .union(PageRoute.names([
            "id", "selector", "name", "revision", "archived", "brief", "pinned_decisions", "icon", "default_view", "key_prefix", "symbol",
            "origin", "workspace_label", "required_gates", "overrides", "cleanup",
        ], below: ["item"]))
        .union(PageRoute.names(["id", "text"], below: ["pinned_decisions"]))
        .union(PageRoute.names(["object_id", "version", "sha256"], below: ["icon"]))
        .union(PageRoute.names(["group_by", "order_by"], below: ["default_view"]))
    static let policyFields: Set<String> = [
        "schema_version", "item", "project_id", "revision", "rules", "routing_preset", "allowed_providers", "roles", "role", "providers",
        "preferred_provider", "review_batch_policy", "text",
    ]
    static let taxonomyFields: Set<String> = [
        "schema_version", "item", "project_id", "revision", "statuses", "tags", "id", "name", "category", "color", "sort_order", "retired",
    ]

    package static let overviewFields = overviewRoutes.reduce(into: Set<String>()) { $0.formUnion($1.fields ?? []) }
    package static let projectInfoFields = infoFields.union(policyFields).union(taxonomyFields)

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
