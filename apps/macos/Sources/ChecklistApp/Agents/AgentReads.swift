import ChecklistTransport
import Foundation

struct AgentPage<Row: Sendable>: Sendable {
    let rows: [Row]
    let next: String?

    init(_ value: WatchValue, rows: [Row]) throws {
        guard value["items"].array.count <= 50, let more = value["has_more"].bool,
              more == (value["next_cursor"].string?.isEmpty == false),
              more || value["next_cursor"] == .null else { throw ClientError.invalidResponse }
        self.rows = rows
        next = value["next_cursor"].string
    }
}

struct AgentComputer: Sendable {
    let id: String
    let label: String
    let lastVerifiedContact: String?
    var identity: OpaqueID { id.opaqueID }

    init(_ row: WatchValue) throws {
        id = try row.requiredText("machine_id")
        label = id == "unknown" ? "Computer unknown" : try row.requiredText("label")
        lastVerifiedContact = row["last_verified_contact_at"].string
    }
}

struct AgentSession: Sendable {
    let id: String
    let label: String
    let provider: String
    let state: String
    let observation: String
    let lastObserved: String?
    var identity: OpaqueID { id.opaqueID }

    init(_ row: WatchValue, machine: String) throws {
        guard (row["machine_id"].string ?? "unknown").opaqueID == machine.opaqueID else {
            throw ClientError.invalidResponse
        }
        id = try row.requiredText("session_id")
        label = try row.requiredText("label")
        provider = try row.requiredText("provider")
        state = try row.requiredText("state")
        observation = try row.requiredText("observation_state")
        lastObserved = row["last_observed_at"].string
    }
}

struct AgentMessage: Identifiable, Sendable {
    struct ID: Hashable, Sendable {
        let projectID: OpaqueID
        let messageID: OpaqueID
        let delivery: OpaqueID?
        let routing: OpaqueID?
        let generation: OpaqueID?

        var project: String { projectID.rawValue }
        var message: String { messageID.rawValue }
    }

    let id: ID
    let group: GroupID
    let ticketKey: String?
    let ticketStatus: String?
    let sender: String
    let origin: String
    let kind: String
    let time: String
    let preview: String
    let truncated: Bool
    let evidence: AgentDeliveryEvidence

    struct GroupID: Hashable, Sendable {
        let projectID: OpaqueID
        let ticket: WatchID?
    }

    init?(_ row: WatchValue, session: String, project: String?) throws {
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

struct AgentDeliveryEvidence: Sendable {
    let state: String?
    let outcome: String?
    let recordedAt: String?
    let updatedAt: String?
    let acknowledgedAt: String?
    let received: Bool

    init(_ row: WatchValue, received: Bool? = nil) {
        state = row["state"].string
        outcome = row["external_outcome"].string ?? row["transport_outcome"].string
        recordedAt = row["delivery_created_at"].string ?? row["created_at"].string ?? row["recorded_at"].string
        updatedAt = row["delivery_updated_at"].string ?? row["updated_at"].string
        acknowledgedAt = row["acknowledged_at"].string
        self.received = received != false && acknowledgedAt?.isEmpty == false &&
            (state == "acknowledged" || state == "addressed")
    }

    var title: String {
        if received { return "Received" }
        return switch state {
        case "acknowledged", "received", nil: "Unavailable"
        case "saved_for_pickup", "pickup_pending": "Saved for pickup"
        case "not_delivered_binding_stale": "Not Delivered (Binding Stale)"
        default: state.map(label) ?? "Unavailable"
        }
    }

    var display: String {
        [title, received && state == "addressed" ? "Addressed" : nil, outcome.map(label),
         recordedAt, updatedAt == recordedAt ? nil : updatedAt, acknowledgedAt].compactMap { $0 }.joined(separator: " · ")
    }
}

struct AgentMessageGroup: Identifiable {
    let id: AgentMessage.GroupID
    let messages: [AgentMessage]

    static func group(_ messages: [AgentMessage]) -> [Self] {
        let grouped = Dictionary(grouping: messages, by: \.group)
        var seen: Set<AgentMessage.GroupID> = []
        return messages.compactMap { row in
            guard seen.insert(row.group).inserted, let group = grouped[row.group] else { return nil }
            return Self(id: row.group, messages: group)
        }
    }

    var title: String { messages.first?.ticketKey ?? "No ticket" }
    var history: Bool { messages.contains { AgentTicket.closed($0.ticketStatus) } }
    var writable: Bool { id.ticket == nil || messages.allSatisfy { AgentTicket.open($0.ticketStatus) } }
}

struct AgentReads: Sendable {
    let client: ChecklistClient
    var windowID: UUID? = nil

    func computers(project: String?, cursor: String?, generation: String?) async throws -> AgentPage<AgentComputer> {
        let page = try await read(["v1", "agents"], project: project, cursor: cursor, generation: generation)
        return try AgentPage(page, rows: page.requireArray("items").map(AgentComputer.init))
    }

    func sessions(machine: String, project: String?, includeEnded: Bool, cursor: String?,
                  generation: String?) async throws -> AgentPage<AgentSession> {
        var arguments = [URLQueryItem(name: "machine_id", value: machine)]
        if includeEnded { arguments.append(.init(name: "include_ended", value: "true")) }
        let page = try await read(["v1", "agents"], project: project, cursor: cursor,
                                  generation: generation, arguments: arguments)
        let rows = try page.requireArray("items").map { try AgentSession($0, machine: machine) }
        return try AgentPage(page, rows: rows.filter { includeEnded || $0.state == "current" })
    }

    static func receivedPath(_ session: String) -> [String] { ["v1", "agents", session, "received"] }

    func received(session: String, project: String?, cursor: String?,
                  generation: String?) async throws -> AgentPage<AgentMessage> {
        let page = try await read(Self.receivedPath(session), project: project, cursor: cursor, generation: generation)
        let rows = try page.requireArray("items").compactMap { try AgentMessage($0, session: session, project: project) }
        guard Set(rows.map(\.id)).count == rows.count else { throw ClientError.invalidResponse }
        return try AgentPage(page, rows: rows)
    }

    func messageText(session: String, message: AgentMessage.ID, generation: String?) async throws -> String {
        try await client.readPlainText(ProjectionQuery(Self.receivedPath(session), arguments: [
            .init(name: "project_id", value: message.project),
            .init(name: "message_id", value: message.message),
        ], projectID: message.project, scopeGeneration: generation, reusable: false).forWorkspaceReader(windowID))
    }

    func recipientGeneration(session: String, project: String) async throws -> String {
        let value = try await read(Self.receivedPath(session), project: project, cursor: nil, generation: nil,
                                   options: .recipientGeneration)
        guard let generation = value["send_target"]["recipient_generation"].string,
              let number = UInt64(generation), number > 0, String(number) == generation else {
            throw WatchIssue.changed
        }
        return generation
    }

    private enum ReadOptions {
        case page, recipientGeneration

        var limit: Int { self == .page ? 25 : 1 }
        var reusable: Bool { self == .page }
    }

    private func read(
        _ path: [String], project: String?, cursor: String?, generation: String?,
        arguments: [URLQueryItem] = [], options: ReadOptions = .page
    ) async throws -> WatchValue {
        var args = arguments + [URLQueryItem(name: "limit", value: String(options.limit))]
        if let project { args.append(.init(name: "project_id", value: project)) }
        if let cursor { args.append(.init(name: "cursor", value: cursor)) }
        let response = try await client.read(ProjectionQuery(path, arguments: args, projectID: project,
                                                   scopeGeneration: generation, reusable: options.reusable).forWorkspaceReader(windowID))
        return try response.decode(WatchValue.self)
    }
}

enum AgentTicket {
    static func closed(_ status: String?) -> Bool {
        ["done", "completed", "canceled", "cancelled"].contains(status ?? "")
    }

    static func open(_ status: String?) -> Bool {
        ["draft", "ready", "queued", "active", "in_progress", "working", "review", "blocked", "parked"]
            .contains(status ?? "")
    }

    static func read(_ id: WatchID, using client: ChecklistClient) async throws -> WatchValue {
        let page = try await client.ownerRead(["v1", "projects", id.project, "tickets", id.id], project: id.project)
        let ticket = page["task"].fields.isEmpty ? page : page["task"]
        guard ticket["project_id"].string.opaqueID == id.project.opaqueID, ticket["id"].string.opaqueID == id.id.opaqueID else {
            throw ClientError.invalidResponse
        }
        return ticket
    }
}
