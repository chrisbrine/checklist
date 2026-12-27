import ChecklistSharedWeb
import Foundation

/// Closed route, reply field, cursor, and SSE invalidation contracts for Agents and Activity surfaces.
/// Depends solely on `ChecklistSharedWeb` and `Foundation`.
package enum PeopleReads {
    static let maxRows = 50
    static let maxSearchBytes = 4_000
    static let maxKindChars = 128
    static let maxReasonChars = 256

    package static let agentsRoutes: [PageRoute] = [
        PageRoute(
            "agents/roster",
            query: [
                "project_id": .project,
                "include_quiet": .words(["true", "false"]),
                "view": .words(["work"]),
                "limit": .number(1...maxRows),
                "cursor": .cursor,
            ]
        ),
        PageRoute(
            "agents",
            query: [
                "project_id": .project,
                "machine_id": .id,
                "include_ended": .words(["true", "false"]),
                "view": .words(["work"]),
                "limit": .number(1...maxRows),
                "cursor": .cursor,
            ]
        ),
        PageRoute(
            "agents/{id}/received",
            query: [
                "project_id": .project,
                "limit": .number(1...maxRows),
                "cursor": .cursor,
            ],
            required: ["project_id"]
        ),
        PageRoute(
            "agents/{id}/received",
            query: [
                "project_id": .project,
                "message_id": .id,
            ],
            required: ["project_id", "message_id"],
            plainText: true
        ),
    ]

    package static let activityRoutes: [PageRoute] = [
        PageRoute(
            "workspace/activity",
            query: [
                "project_id": .project,
                "text": .text(maxSearchBytes),
                "limit": .number(1...maxRows),
                "cursor": .cursor,
            ]
        ),
    ]

    static let pageFields: Set<String> = [
        "schema_version", "project_id", "parent_id", "rows", "has_more", "next_cursor",
    ]
    static let computerFields: Set<String> = [
        "id", "project_id", "label", "session_count", "name_source", "platform", "sessions",
    ]
    static let sessionFields: Set<String> = [
        "id", "project_id", "label", "machine_id", "provider", "lifecycle", "role", "observation",
        "activity", "last_contact", "platform", "environment", "stated_role", "work",
    ]
    static let statedFields: Set<String> = ["role", "note", "stated_at"]
    static let workFields: Set<String> = ["kind", "project_id", "id", "key", "title", "state", "role", "since"]
    static let receivedFields: Set<String> = [
        "id", "project_id", "kind", "session_id", "task_id", "message_id", "sender", "origin", "created_at",
        "text_preview", "truncated", "delivery_state", "acknowledged_at", "task_key", "task_title", "status_category",
        "purpose", "action_requested", "expected_response_state",
    ]

    package static let agentsFields = pageFields.union(computerFields).union(sessionFields).union(statedFields)
        .union(workFields.subtracting(["key"])).union(["work.key"]).union(receivedFields)

    static let activityPageFields: Set<String> = [
        "schema_version", "workspace_version", "surface", "project_id",
        "rows", "total", "has_more", "next_cursor", "previous_cursor",
    ]
    static let eventFields: Set<String> = ["id", "project_id", "kind", "created_at", "data", "task_id"]
    package static let activityFields = activityPageFields.union(eventFields).union(["data.reason"])

    package static let agentsCursors: [String: String] = ["next_cursor": "cursor"]
    package static let activityCursors: [String: String] = [
        "next_cursor": "cursor",
        "previous_cursor": "cursor",
    ]

    private static let agentsFamilies: [String: [String]] = [
        "project": ["agents", "projects"],
        "project_settings": ["agents", "projects"],
        "machine": ["agents"],
        "session": ["agents"],
        "agent": ["agents"],
        "grant": ["agents"],
        "orchestrator": ["agents"],
        "task": ["agents", "tickets", "triages", "received"],
        "ticket": ["agents", "tickets", "triages", "received"],
        "status": ["agents", "tickets", "triages", "received"],
        "claim": ["agents", "tickets", "triages"],
        "attempt": ["agents", "tickets", "triages"],
        "review": ["agents", "tickets", "triages"],
        "review_request": ["agents", "tickets", "triages"],
        "finding": ["agents", "tickets", "triages"],
        "triage": ["agents", "tickets", "triages"],
        "group": ["agents", "tickets", "triages"],
        "batch": ["agents", "tickets", "triages"],
        "message": ["agents", "received"],
        "delivery": ["agents", "received"],
        "conversation": ["agents", "received"],
        "backup": [], "backup_generation": [], "browser_reader": [], "direction": [],
        "epic": [], "integration": [], "policy": [], "relation": [], "restore": [],
        "tag": [], "taxonomy": [], "workspace": [],
    ]

    private static let activityFamilies: [String: [String]] = [
        "project": ["projects", "history"],
        "project_settings": ["projects", "history"],
        "task": ["history", "tickets", "received"],
        "ticket": ["history", "tickets", "received"],
        "attempt": ["history", "tickets"],
        "claim": ["history", "tickets"],
        "review": ["history", "tickets"],
        "review_request": ["history", "tickets"],
        "finding": ["history", "tickets"],
        "manifest": ["history", "tickets"],
        "attachment": ["history", "tickets"],
        "object": ["history", "tickets"],
        "relation": ["history", "tickets"],
        "import_receipt": ["history", "tickets"],
        "request": ["history", "tickets"],
        "human_request": ["history", "tickets"],
        "triage": ["history", "tickets"],
        "group": ["history", "tickets"],
        "batch": ["history", "tickets"],
        "epic": ["history", "tickets"],
        "status": ["history", "tickets"],
        "tag": ["history", "tickets"],
        "taxonomy": ["history", "tickets"],
        "policy": ["history", "tickets"],
        "retention": ["history", "tickets", "received"],
        "visibility": ["history", "tickets", "received"],
        "message": ["history", "received"],
        "delivery": ["history", "received"],
        "conversation": ["history", "received"],
        "session": ["history", "received"],
        "machine": ["history"],
        "agent": ["history"],
        "orchestrator": ["history"],
        "backup": [], "backup_generation": [], "browser_reader": [], "direction": [],
        "restore": [], "workspace": [],
    ]

    package static func agentsClasses(family: String?, kind: String) -> [String] {
        if family?.hasPrefix("media_") == true { return [] }
        return agentsFamilies[family ?? kind] ?? ["agents", "tickets", "triages", "received"]
    }

    package static func activityClasses(family: String?, kind: String) -> [String] {
        if family?.hasPrefix("media_") == true { return [] }
        return activityFamilies[family ?? kind] ?? ["history", "tickets", "received"]
    }

    static func isAbsent(_ value: PageValue) -> Bool {
        value.text == nil && value.number == nil && value.flag == nil && value.rows.isEmpty && value.names.isEmpty
    }

    static func decimalCount(_ text: String?) -> UInt64? {
        guard let text, let value = UInt64(text), String(value) == text else { return nil }
        return value
    }

    static func validPagination(reply: PageValue, rowCount: Int) -> Bool {
        guard rowCount <= maxRows, let hasMore = reply["has_more"].flag else { return false }
        let next = reply["next_cursor"]
        if hasMore {
            guard let cursor = next.text, !cursor.isEmpty else { return false }
            return rowCount > 0
        }
        return isAbsent(next)
    }

    static func validSearchText(_ text: String) -> Bool {
        text.utf8.count <= maxSearchBytes
            && !text.unicodeScalars.contains { $0.properties.generalCategory == .control }
    }

    static func canonicalJSON(_ value: Any) -> String? {
        guard JSONSerialization.isValidJSONObject(value),
              let data = try? JSONSerialization.data(
                withJSONObject: value,
                options: [.sortedKeys, .withoutEscapingSlashes]
              )
        else { return nil }
        return String(decoding: data, as: UTF8.self)
    }
}

extension PageValue {
    func boundedText(_ limit: Int) -> Bool {
        guard let text else { return false }
        return !text.isEmpty && text.unicodeScalars.count <= limit
    }

    /// Match the host's opaque identifier bound without normalizing the stored bytes.
    var validID: PageID? {
        guard let text, !text.isEmpty, text.utf8.count <= 512,
              !text.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) else { return nil }
        return PageID(text)
    }
}
