import ChecklistOwner
import ChecklistTransport
import Foundation

package struct ConversationAccess: Equatable, Sendable {
    package enum Operation: String, Sendable {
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

    struct Basis {
        let operation: Operation
        let revision: Int64
        let generation: Int64
        let installation: OpaqueID

        init(operation: Operation, revision: Int64, generation: Int64, installation: OpaqueID) {
            self.operation = operation
            self.revision = revision
            self.generation = generation
            self.installation = installation
        }

        init?(_ content: Data) {
            let fields = String(decoding: content, as: UTF8.self).split(separator: "\n", maxSplits: 3)
            guard fields.count == 4, let operation = Operation(rawValue: String(fields[0])),
                  let revision = Int64(fields[1]), revision > 0, let generation = Int64(fields[2]), generation > 0 else { return nil }
            self.init(operation: operation, revision: revision, generation: generation, installation: String(fields[3]).opaqueID)
        }
    }

    package let address: ConversationAddress
    package let operation: Operation

    package init?(ticket: WatchID, record: WatchValue) {
        guard let address = ConversationAddress(ticket: ticket, record: record),
              let operation = Self.operation(for: record) else { return nil }
        self.address = address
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
        DraftScope(projectID: address.ticket.project, form: "conversation_access:" + subject)
    }

    var commandFeature: CommandFeature {
        let fields = [operation.rawValue, String(address.revision), String(address.generation), address.installation.rawValue]
        return CommandFeature(scope: feature, content: Data(fields.joined(separator: "\n").utf8))
    }

    private var subject: String { Self.digest([address.ticket.id, address.session.rawValue]) }

    private static func digest(_ fields: [String]) -> String {
        let framed = fields.map { "\($0.utf8.count):\($0)" }.joined()
        return Data(framed.utf8).ownerDigest
    }

    func action(using client: ChecklistClient, selected: @escaping @MainActor @Sendable () -> Bool) throws -> OwnerAction {
        try OwnerAction(operation.rawValue, project: address.ticket.project, subject: subject,
                        fields: address.signedArguments) {
            guard await selected() else { throw WatchIssue.changed }
            let rows = try await TicketConversation.read(self.address.ticket, using: client)
            guard rows.contains(where: { $0.access == self }), await selected() else { throw WatchIssue.changed }
        }
    }

    func receipt(_ result: WatchValue, original: Data? = nil) throws -> String {
        guard let basis = receiptBasis(result, original: original), basis.installation == address.installation,
              address.matchesReceipt(result, basis: basis) else {
            throw ClientError.invalidResponse
        }
        switch (result["allowed"].bool == true, result["disconnected"].bool == true) {
        case (true, false) where basis.operation == .allow && result["state"].string == "reconnect_pending":
            return "The conversation can reconnect."
        case (false, true) where basis.operation == .disconnect && result["state"].string == "revoked":
            _ = try result.requireArray("released_attempt_ids")
            let pending = try result.requireArray("pending_attempt_ids")
            return pending.isEmpty
                ? "Conversation disconnected." : "Conversation disconnected. Retained claims need recovery."
        default:
            throw ClientError.invalidResponse
        }
    }

    private func receiptBasis(_ result: WatchValue, original: Data?) -> Basis? {
        guard let original else {
            return Basis(operation: operation, revision: address.revision, generation: address.generation,
                         installation: address.installation)
        }
        return Basis(original) ?? legacyBasis(result, digest: original)
    }

    private func legacyBasis(_ result: WatchValue, digest: Data) -> Basis? {
        let operation: Operation
        switch result["state"].string {
        case "revoked": operation = .disconnect
        case "reconnect_pending": operation = .allow
        default: return nil
        }
        let rotation: Int64 = operation == .disconnect ? 1 : 0
        guard let nextRevision = result["revision"].integer, nextRevision > 1,
              let next = result["authorization_generation"].string,
              let nextGeneration = Int64(next), nextGeneration > rotation else { return nil }
        let revision = nextRevision - 1
        let generation = nextGeneration - rotation
        let fields = [operation.rawValue, String(revision), address.installation.rawValue, String(generation)]
        guard digest == Data(Self.digest(fields).utf8) else { return nil }
        return Basis(operation: operation, revision: revision, generation: generation, installation: address.installation)
    }
}
