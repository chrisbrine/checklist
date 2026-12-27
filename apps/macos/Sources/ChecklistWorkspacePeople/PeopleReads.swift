import ChecklistSharedWeb
import Foundation

/// Closed route, reply field, cursor, and SSE invalidation contracts for Agents and Activity surfaces.
/// Depends solely on `ChecklistSharedWeb` (no WebKit, signing, owner, or transport modules).
package enum PeopleReads {
    package static let agentsRoutes: [PageRoute] = [
        PageRoute(
            "agents/roster",
            query: [
                "project_id": .project,
                "include_quiet": .words(["true", "false"]),
                "view": .words(["work"]),
                "limit": .number(1...50),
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
                "limit": .number(1...50),
                "cursor": .cursor,
            ]
        ),
        PageRoute(
            "agents/{id}/received",
            query: [
                "project_id": .project,
                "limit": .number(1...50),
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
                "text": .text(4_000),
                "limit": .number(1...50),
                "cursor": .cursor,
            ]
        ),
    ]

    package static let agentsFields: Set<String> = [
        "schema_version", "project_id", "parent_id", "rows", "has_more", "next_cursor",
        "id", "label", "status", "session_count", "last_seen_at", "sessions",
        "machine_id", "provider", "lifecycle", "role", "observation",
        "started_at", "ended_at", "stated_role", "work", "current_work",
        "kind", "key", "title", "state", "triage_id", "task_id",
        "session_id", "message_id", "sender", "origin", "purpose",
        "expected_response_state", "delivery_state", "action_requested",
        "created_at", "acknowledged_at", "text_preview", "truncated",
    ]

    package static let activityFields: Set<String> = [
        "schema_version", "project_id", "total", "rows",
        "has_more", "next_cursor", "previous_cursor",
        "id", "kind", "entity_kind", "entity_id", "task_id", "task_key",
        "actor", "summary", "reason", "occurred_at", "visibility",
    ]

    package static let agentsCursors: [String: String] = ["next_cursor": "cursor"]
    package static let activityCursors: [String: String] = [
        "next_cursor": "cursor",
        "previous_cursor": "cursor",
    ]

    package static func agentsClasses(family: String?, kind: String) -> [String] {
        switch family ?? kind {
        case "session", "machine", "project":
            return ["agents"]
        case "task", "ticket", "triage", "group", "attempt":
            return ["agents", "tickets", "triages"]
        case "message", "delivery":
            return ["agents", "received"]
        default:
            return []
        }
    }

    package static func activityClasses(family: String?, kind: String) -> [String] {
        switch family ?? kind {
        case "task", "ticket", "message", "delivery", "conversation", "session":
            return ["history", "tickets", "received"]
        default:
            return []
        }
    }

    static func surfaceCapabilities(for requests: [String: PageRequestRule]) -> [String] {
        Set(requests.keys).union(["chrome", "native_page"]).sorted()
    }

    @MainActor
    static func openProjectAction(
        _ project: PageID,
        allowed: Set<PageID>,
        open: @escaping @MainActor (PageID) -> Void
    ) throws -> @MainActor () -> Void {
        guard allowed.contains(project) else { throw PageRefusal() }
        return { open(project) }
    }
}

@MainActor
protocol PeopleActionSurface: PageSurface {
    func offerTitle(for kind: String) -> String
    func resolveAction(for request: PageRequest) throws -> @MainActor () -> Void
    func submitOffer(_ label: String, action: @escaping @MainActor () -> Void)
}

extension PeopleActionSurface {
    package func perform(_ request: PageRequest) async throws -> [String: String] {
        try resolveAction(for: request)()
        return [:]
    }

    package func offer(_ request: PageRequest) {
        guard (try? resolveAction(for: request)) != nil else { return }
        submitOffer(offerTitle(for: request.kind)) { [weak self] in
            try? self?.resolveAction(for: request)()
        }
    }
}
