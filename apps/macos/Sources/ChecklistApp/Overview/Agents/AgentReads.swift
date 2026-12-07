import ChecklistOwner
import ChecklistWatchCore
import ChecklistTransport
import Foundation

package struct AgentPage<Row: Sendable>: Sendable {
    package let rows: [Row]
    package let next: String?

    package init(_ value: WatchValue, rows: [Row]) throws {
        let cursor = value.fields["next"] ?? value["next_cursor"]
        let next = cursor.string
        guard value["items"].array.count <= 50, cursor == .null || next?.isEmpty == false,
              value.fields["next_cursor"].map({ $0 == cursor }) != false,
              value.fields["has_more"].map({ $0.bool == (next != nil) }) != false,
              value.fields["next"] != nil || value["has_more"].bool != nil else {
            throw ClientError.invalidResponse
        }
        self.rows = rows
        self.next = next
    }

    package init(rows: [Row], next: String? = nil) {
        self.rows = rows
        self.next = next
    }
}

package struct AgentComputer: Sendable {
    static let unnamed = "Unnamed computer"
    package let id: String
    package let label: String
    package let nameHelp: String?
    package let platform: String
    package let lastVerifiedContact: String?
    package var identity: OpaqueID { id.opaqueID }

    package init(_ row: WatchValue) throws {
        id = try row.requiredText("machine_id")
        let display = Self.legacyDisplay(row, id: id)
        label = display.label
        nameHelp = display.help
        platform = row["platform"].string ?? "unknown"
        lastVerifiedContact = row["last_verified_contact_at"].string
    }

    static func legacyDisplay(_ row: WatchValue, id: String) -> (label: String, help: String?) {
        let short = id.count > 18 ? "\(id.prefix(8))…\(id.suffix(8))" : id
        let name = meaningfulName([row["name"].string, row["label"].string], excluding: [id, short])
        return (name ?? unnamed, name == nil && id.opaqueID != "unknown".opaqueID ? short : nil)
    }

    static func meaningfulName(_ labels: [String?], excluding aliases: [String] = []) -> String? {
        let placeholders = ["Computer", "Computer unknown", unnamed] + aliases
        for label in labels.compactMap({ $0?.trimmingCharacters(in: .whitespacesAndNewlines) })
            where !label.isEmpty && !placeholders.contains(where: { label.caseInsensitiveCompare($0) == .orderedSame }) {
            return label
        }
        return nil
    }
}

package struct AgentSession: Sendable {
    package let id: String
    package let label: String
    package let provider: String
    package let state: String
    package let observation: String
    package let lastObserved: String?
    package let model: String?
    package let startedAt: String?
    package var lastSeen: String? { observation == "observed" ? lastObserved : nil }
    package var identity: OpaqueID { id.opaqueID }

    package init(_ row: WatchValue, machine: String) throws {
        guard (row["machine_id"].string ?? "unknown").opaqueID == machine.opaqueID else {
            throw ClientError.invalidResponse
        }
        id = try row.requiredText("session_id")
        label = try row.requiredText("label")
        provider = try row.requiredText("provider")
        state = try row.requiredText("state")
        observation = try row.requiredText("observation_state")
        lastObserved = row["last_observed_at"].string
        model = row["model"].string
        startedAt = row["started_at"].string
    }

    package init(roster row: WatchValue) throws {
        id = try row.requiredText("session_id")
        label = try row.requiredText("label")
        provider = try row.requiredText("provider")
        state = try row.requiredText("state")
        guard ["active", "quiet"].contains(state) else { throw ClientError.invalidResponse }
        lastObserved = row["last_seen"].string
        observation = lastObserved == nil ? "unknown" : "observed"
        model = row["model"].string
        startedAt = row["started_at"].string
    }
}

package struct AgentMessage: Identifiable, Sendable {
    package struct ID: Hashable, Sendable {
        package let projectID: OpaqueID
        package let messageID: OpaqueID
        package let delivery: OpaqueID?
        package let routing: OpaqueID?
        package let generation: OpaqueID?

        package var project: String { projectID.rawValue }
        package var message: String { messageID.rawValue }
    }

    package let id: ID
    package let group: GroupID
    package let ticketKey: String?
    package let ticketStatus: String?
    package let sender: String
    package let origin: String
    package let kind: String
    package let time: String
    package let preview: String
    package let truncated: Bool
    package let evidence: AgentDeliveryEvidence

    package struct GroupID: Hashable, Sendable {
        package let projectID: OpaqueID
        package let ticket: WatchID?
    }

    package init?(_ row: WatchValue, session: String, project: String?) throws {
        let receipt = row["receipt"] == .null ? row : row["receipt"]
        guard receipt["recipient_session_id"].string.opaqueID == session.opaqueID else { return nil }
        let delivery = receipt["delivery_id"].string.flatMap { $0.isEmpty ? nil : $0 }
        let routing = receipt["routing_id"].string.flatMap { $0.isEmpty ? nil : $0 }
        guard delivery != nil || routing != nil else { return nil }
        let scope = try row.requiredText("project_id")
        guard project == nil || scope.opaqueID == project.opaqueID else { throw ClientError.invalidResponse }
        let task = row["task_id"].string
        guard task?.isEmpty != true, task != nil || row["task_id"] == .null else {
            throw ClientError.invalidResponse
        }
        id = try ID(projectID: scope.opaqueID, messageID: row.requiredText("message_id").opaqueID,
                    delivery: delivery.opaqueID, routing: routing.opaqueID,
                    generation: (receipt["recipient_generation"].string ?? receipt["recipient_authorization_generation"].string).opaqueID)
        group = GroupID(projectID: scope.opaqueID, ticket: task.map { WatchID(scope, $0) })
        ticketKey = try task.map { _ in try row.requiredText("task_key") }
        ticketStatus = try task.map { _ in
            try row["status_category"] == .null ? row.requiredText("ticket_status_category") : row.requiredText("status_category")
        }
        sender = try row["sender"].fields.isEmpty ? row.requiredText("sender") : row["sender"].requiredText("display_name")
        origin = try row.requiredText("origin")
        kind = try row.requiredText("kind")
        time = try row.requiredText("created_at")
        guard let preview = row["body_preview"].string ?? row["text_preview"].string, preview.utf8.count <= 8192,
              let truncated = row["body_truncated"].bool ?? row["truncated"].bool else { throw ClientError.invalidResponse }
        self.preview = preview
        self.truncated = truncated
        evidence = AgentDeliveryEvidence(receipt, received: row["received"].bool)
    }
}

package struct AgentDeliveryEvidence: Sendable {
    package let state: String?
    package let outcome: String?
    package let recordedAt: String?
    package let updatedAt: String?
    package let acknowledgedAt: String?
    package let received: Bool

    package init(_ row: WatchValue, received: Bool? = nil) {
        state = row["state"].string
        outcome = row["external_outcome"].string ?? row["transport_outcome"].string
        recordedAt = row["delivery_created_at"].string ?? row["created_at"].string ?? row["recorded_at"].string
        updatedAt = row["delivery_updated_at"].string ?? row["updated_at"].string
        acknowledgedAt = row["acknowledged_at"].string
        self.received = received != false && acknowledgedAt?.isEmpty == false &&
            (state == "acknowledged" || state == "addressed")
    }

    package var title: String {
        if received { return "Received" }
        return switch state {
        case "acknowledged", "received", nil: "Unavailable"
        case "saved_for_pickup", "pickup_pending": "Saved for pickup"
        case "not_delivered_binding_stale": "Not Delivered (Binding Stale)"
        default: state.map(label) ?? "Unavailable"
        }
    }

}

package struct AgentMessageGroup: Identifiable {
    package let id: AgentMessage.GroupID
    package let messages: [AgentMessage]

    package static func group(_ messages: [AgentMessage]) -> [Self] {
        let grouped = Dictionary(grouping: messages, by: \.group)
        var seen: Set<AgentMessage.GroupID> = []
        return messages.compactMap { row in
            guard seen.insert(row.group).inserted, let group = grouped[row.group] else { return nil }
            return Self(id: row.group, messages: group)
        }
    }

    package var title: String { messages.first?.ticketKey ?? "No ticket" }
    package var history: Bool { messages.contains { AgentTicket.closed($0.ticketStatus) } }
    package var writable: Bool { id.ticket == nil || messages.allSatisfy { AgentTicket.open($0.ticketStatus) } }
}

extension AgentMessage {
    package static func page(_ value: WatchValue, session: String, project: String?) throws -> AgentPage<AgentMessage> {
        let items = try value.requireArray("items")
        let rows = try items.compactMap { try AgentMessage($0, session: session, project: project) }
        guard Set(rows.map(\.id)).count == rows.count else { throw ClientError.invalidResponse }
        return try AgentPage(value, rows: rows)
    }
}

package enum AgentTicket {
    package static func closed(_ status: String?) -> Bool {
        ["done", "completed", "canceled", "cancelled"].contains(status ?? "")
    }

    package static func open(_ status: String?) -> Bool {
        ["draft", "ready", "queued", "active", "in_progress", "working", "review", "blocked", "parked"]
            .contains(status ?? "")
    }

    package static func read(_ id: WatchID, using client: ChecklistClient) async throws -> WatchValue {
        let page = try await client.ownerRead(["v1", "projects", id.project, "tickets", id.id], project: id.project)
        let ticket = page["task"].fields.isEmpty ? page : page["task"]
        guard ticket["project_id"].string.opaqueID == id.project.opaqueID, ticket["id"].string.opaqueID == id.id.opaqueID else {
            throw ClientError.invalidResponse
        }
        return ticket
    }
}
