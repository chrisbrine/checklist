import ChecklistOwner
import ChecklistTransport
import Foundation

struct AgentNoteTarget: Sendable, Equatable {
    let session: String
    let project: String
    let ticket: WatchID?

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.session.opaqueID == rhs.session.opaqueID && lhs.project.opaqueID == rhs.project.opaqueID && lhs.ticket == rhs.ticket
    }

    var draft: DraftScope {
        // Frame the raw UTF-8 fields before hashing so even two 512-byte IDs fit the form key.
        let framed = "\(session.utf8.count):\(session)" + (ticket.map { "\($0.id.utf8.count):\($0.id)" } ?? "")
        return DraftScope(projectID: project, form: "agent-note:" + Data(framed.utf8).ownerDigest)
    }
}

struct AgentNoteDestination: Equatable, Sendable {
    let target: AgentNoteTarget
    let generation: String

    static func read(_ client: ChecklistClient, target: AgentNoteTarget) async throws -> Self {
        if let ticket = target.ticket {
            guard ticket.project.opaqueID == target.project.opaqueID else { throw ClientError.invalidRequest }
            let record = try await AgentTicket.read(ticket, using: client)
            guard AgentTicket.open(record["status_category"].string), record["archived"].bool != true,
                  record["trashed"].bool != true else { throw WatchIssue.changed }
        }
        let generation = try await AgentReads(client: client).recipientGeneration(session: target.session, project: target.project)
        return Self(target: target, generation: generation)
    }

    func action(body: String, using client: ChecklistClient) throws -> OwnerAction {
        guard !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, body.utf8.count <= 16_000 else {
            throw ClientError.invalidRequest
        }
        var fields: [String: WatchValue] = [
            "body": .string(body),
            "kind": .string("note"),
            "recipient": .object(["kind": .string("session"), "session_id": .string(target.session)]),
            "expected_recipient_generation": .string(generation),
        ]
        fields["task_id"] = target.ticket.map { .string($0.id) }
        return try OwnerAction("message_send", project: target.project, subject: target.draft.form, fields: fields) {
            guard try await Self.read(client, target: target) == self else { throw WatchIssue.changed }
        }
    }

    static func evidence(_ data: WatchValue, session: String) -> [AgentDeliveryEvidence] {
        (data["deliveries"].array + data["delivery_omissions"].array)
            .filter { $0["recipient_session_id"].string.opaqueID == session.opaqueID }
            .map { AgentDeliveryEvidence($0, received: $0["received"].bool) }
    }
}

package func agentActionIssue(_ error: any Error) -> String {
    switch error {
    case WatchIssue.changed:
        "The destination changed. Select it again before signing."
    case ClientError.refused(_, let code):
        code.map { "Request refused · \($0)" } ?? "Request refused."
    default:
        ownerIssue(error)
    }
}
