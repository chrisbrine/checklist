import ChecklistTransport
import Foundation

/// Keep service continuations local. Even within one view, a continuation for
/// directions cannot stand in for tickets, or for another list or filter.
struct DesktopProjection {
    private struct Continuation {
        let scope: Data
        let cursor: String
    }
    private var cursors: [String: Continuation] = [:]
    private var issued: [String] = []
    private static let paging: Set<String> = ["cursor", "directions", "tickets"]

    static func scope(_ path: [String], _ args: [URLQueryItem], _ name: String) throws -> Data {
        let parameters = args.filter { !paging.contains($0.name) }
            .sorted { $0.name < $1.name }.flatMap { [$0.name, $0.value ?? ""] }
        return try JSONEncoder().encode([path, parameters, [name]])
    }

    func resolve(_ route: NativeProjection.Route) throws -> [URLQueryItem] {
        try route.arguments.map { argument in
            guard Self.paging.contains(argument.name) else { return argument }
            guard let key = argument.value, let entry = cursors[key] else {
                // The page may outlive a cached continuation. Restart that list
                // through the same 409 response as an expired service cursor.
                throw ClientError.refused(status: 409, code: "CURSOR_RESET")
            }
            guard try entry.scope == Self.scope(route.path, route.arguments, argument.name) else { throw WatchIssue.denied }
            return URLQueryItem(name: argument.name, value: entry.cursor)
        }
    }

    mutating func project(_ data: Data, query: ProjectionQuery) throws -> WatchValue {
        let value = try JSONDecoder().decode(WatchValue.self, from: data)["data"]
        guard case .object = value else { throw WatchIssue.changed }
        return try checked(value, path: [], query: query)
    }

    private mutating func checked(_ value: WatchValue, path: [String], query: ProjectionQuery) throws -> WatchValue {
        switch value {
        case .object(let fields):
            var result: [String: WatchValue] = [:]
            for (name, child) in fields {
                let ticketKey = name == "key" && ["task", "tickets"].contains(path.last ?? "")
                guard Self.allowed.contains(name) || ticketKey else { throw WatchIssue.denied }
                result[name] = try checked(child, path: path + [name], query: query)
            }
            return .object(result)
        case .array(let list):
            return try .array(list.map { try checked($0, path: path, query: query) })
        case .string(let text):
            if let name = Self.cursorNames[path.last ?? ""] { return try mask(text, name: name, query: query) }
            return value
        default: return value
        }
    }

    private static let cursorNames = ["next_cursor": "cursor", "more_directions": "directions", "more_tickets": "tickets"]

    private mutating func mask(_ cursor: String, name: String, query: ProjectionQuery) throws -> WatchValue {
        let binding = try Self.scope(query.path, query.arguments, name)
        let key = (Data((query.scopeGeneration ?? "").utf8) + binding + Data(cursor.utf8)).sha256
        if cursors[key] == nil {
            if issued.count == 512 { cursors[issued.removeFirst()] = nil }
            issued.append(key)
        }
        cursors[key] = Continuation(scope: binding, cursor: cursor)
        return .string(key)
    }

    private static let allowed: Set<String> = [
        "schema_version", "project_id", "parent_id", "rows", "item", "has_more", "next_cursor", "id", "selector",
        "name", "revision", "archived", "brief", "pinned_decisions", "text", "icon", "object_id", "version", "sha256",
        "open_count", "snoozed_count", "answered_count", "review_count", "review_type_count", "task_id", "form_revision",
        "kind", "target_id", "round_id", "title", "status", "blocking", "created_at", "originals", "review",
        "reference_id", "filename", "size", "candidate", "reference", "take", "place", "label", "round_title",
        "candidates", "frame_rate", "suggestion", "disposition", "note", "source", "author", "media_type", "display_name",
        "preview_available", "preview", "availability",
        "state", "enabled", "type_id", "type_title", "type_retired", "item_count", "waiting_count", "task", "status_name",
        "summary", "layout", "fields", "slots", "rubric", "direction_count", "directions", "more_directions",
        "context_changed", "cancel_reason", "predecessor_round_id", "result", "sent_at", "ticket_count", "tickets",
        "more_tickets", "unsent", "without_ticket", "loops", "review_in_draft", "frame_rate_field_id", "primary_slot_id",
        "reference_slot_ids", "choices", "truncated", "counts", "marks", "total", "shown", "pending", "accepted",
        "changes_requested", "needs_look", "stale", "excluded", "order", "published", "ready", "metadata", "group_path",
        "hint", "advice_count", "advised_candidates", "missing", "texts", "decision", "field_id", "value", "reason",
        "decided_at", "current", "advice", "follow_up", "item_id", "source_name",
    ]
}
