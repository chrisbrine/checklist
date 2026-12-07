import ChecklistOwner
import ChecklistTransport
import Foundation

struct ConversationAccess: Equatable, Sendable {
    enum Operation: String, Sendable {
        case disconnect = "connection_revoke"
        case allow = "connection_allow"

        var label: String { self == .disconnect ? "Disconnect" : "Allow again" }
        var confirmation: String {
            switch self {
            case .disconnect:
                "This fences the conversation’s Checklist access and returns eligible claims to the queue. Active source checks and writable contributors may retain reservations for recovery."
            case .allow:
                "This permits verified reconnection after retained claims are recovered. Earlier claims and deliveries stay fenced."
            }
        }
    }

    let ticket: WatchID
    let session: OpaqueID
    let installation: OpaqueID
    let generation: OpaqueID
    let revision: Int64
    let operation: Operation

    init?(ticket: WatchID, record: WatchValue) {
        guard record["project_id"].string.opaqueID == ticket.project.opaqueID,
              record["role"].string == "worker",
              let provider = record["provider"].string, ContinuationProvider(rawValue: provider) != nil,
              let session = try? record.requiredText("id"), let installation = try? record.requiredText("installation"),
              let generation = try? record.requiredText("authorization_generation"),
              let revision = try? record.requiredRevision(), let operation = Self.operation(for: record) else { return nil }
        self.ticket = ticket
        self.session = session.opaqueID
        self.installation = installation.opaqueID
        self.generation = generation.opaqueID
        self.revision = revision
        self.operation = operation
    }

    private static func operation(for record: WatchValue) -> Operation? {
        let state = record["state"].string ?? ""
        if record["owner_revoked"].bool == true { return ["revoked", "ended"].contains(state) ? .allow : nil }
        let connected = ["active", "connected"].contains(state)
        if connected || record["owner_reconnect_allowed"].bool == true { return .disconnect }
        return nil
    }

    var feature: DraftScope {
        DraftScope(projectID: ticket.project, form: "conversation_access:" + subject)
    }

    var commandFeature: CommandFeature {
        let fields = [operation.rawValue, String(revision), installation.rawValue, generation.rawValue]
        return CommandFeature(scope: feature, content: Data(Self.digest(fields).utf8))
    }

    private var subject: String { Self.digest([ticket.id, session.rawValue]) }

    private static func digest(_ fields: [String]) -> String {
        let framed = fields.map { "\($0.utf8.count):\($0)" }.joined()
        return Data(framed.utf8).ownerDigest
    }

    func action(using client: ChecklistClient, selected: @escaping @MainActor @Sendable () -> Bool) throws -> OwnerAction {
        try OwnerAction(operation.rawValue, project: ticket.project, subject: subject, fields: [
            "task_id": .string(ticket.id), "session_id": .string(session.rawValue),
            "installation": .string(installation.rawValue), "expected_revision": .integer(revision),
        ]) {
            guard await selected() else { throw WatchIssue.changed }
            let rows = try await TicketConversation.read(self.ticket, using: client)
            guard rows.contains(where: { $0.access == self }), await selected() else { throw WatchIssue.changed }
        }
    }

    func receipt(_ result: WatchValue) throws -> String {
        guard result["session_id"].string.opaqueID == session,
              result["project_id"] == .null || result["project_id"].string.opaqueID == ticket.project.opaqueID else {
            throw ClientError.invalidResponse
        }
        switch (result["allowed"].bool == true, result["disconnected"].bool == true) {
        case (true, false) where result["state"].string == "reconnect_pending":
            return "The conversation can reconnect."
        case (false, true):
            let pending = try result.requireArray("pending_attempt_ids")
            return pending.isEmpty
                ? "Conversation disconnected." : "Conversation disconnected. Retained claims need recovery."
        default:
            throw ClientError.invalidResponse
        }
    }
}
