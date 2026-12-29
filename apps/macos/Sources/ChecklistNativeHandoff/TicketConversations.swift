import ChecklistOwner
import ChecklistTransport
import Foundation

package struct TicketConversation: Identifiable, Sendable {
    package let id: OpaqueID
    let revision: Int64
    let generation: OpaqueID
    let label: String
    let provider: String
    let state: String
    let proof: String?
    let binding: String?
    let lastSeen: String?
    let access: ConversationAccess?

    var readinessAddress: ConversationAddress? {
        ["active", "connected"].contains(state) ? access?.address : nil
    }

    init(ticket: WatchID, record: WatchValue) throws {
        guard record["project_id"].string.opaqueID == ticket.project.opaqueID else {
            throw ClientError.invalidResponse
        }
        id = try record.requiredText("id").opaqueID
        revision = try record.requiredRevision()
        generation = try record.requiredText("authorization_generation").opaqueID
        provider = try record.requiredText("provider")
        state = try record.requiredText("state")
        label = record.text("label") ?? "Session " + String(id.rawValue.prefix(8))
        proof = record["proof_level"].string
        binding = record["binding"].string
        lastSeen = record["last_seen"].string
        access = ConversationAccess(ticket: ticket, record: record)
    }

    static func read(_ ticket: WatchID, using client: ChecklistClient) async throws -> [Self] {
        let response = try await client.ownerRead(["v1", "projects", ticket.project, "sessions"], project: ticket.project,
                                                  arguments: [.init(name: "task_id", value: ticket.id)])
        return try decode(ticket, response: response)
    }

    static func decode(_ ticket: WatchID, response: WatchValue) throws -> [Self] {
        let sessions = try response.requireArray("sessions").map { try Self(ticket: ticket, record: $0) }
        guard Set(sessions.map(\.id)).count == sessions.count else { throw ClientError.invalidResponse }
        return sessions
    }

    static func readinessHandler(_ sessions: [Self], for ticket: WatchID, record: WatchValue) -> Self? {
        let matches = sessions.filter { $0.isCurrentHandler(for: ticket, record: record) }
        guard matches.count == 1, let handler = matches.first, handler.readinessAddress != nil else { return nil }
        return handler
    }

    func isCurrentHandler(for ticket: WatchID, record: WatchValue) -> Bool {
        guard NativeTicketTarget.matches(ticket, record) else { return false }
        let route = record["owner_note_destination"]
        guard route["project_id"].string.opaqueID == ticket.project.opaqueID,
              route["task_id"].string.opaqueID == ticket.id.opaqueID else { return false }
        return route["recipients"].array.contains {
            $0["role"].string == "handler" && $0["session_id"].string.opaqueID == id &&
                $0["authorization_generation"].string.opaqueID == generation
        }
    }

    var proofLabel: String {
        switch proof {
        case "app_level": "Verified app-level proof"
        case "isolated": "Verified isolated proof"
        default: "Proof level unavailable"
        }
    }
}
