import ChecklistTransport
import Foundation

struct CodexHandoff: Sendable {
    enum Failure: String, Hashable, Sendable {
        case unavailable, refused, failed

        var label: String {
            switch self {
            case .unavailable: "Native Codex start is unavailable."
            case .refused: "Native Codex start was refused."
            case .failed: "Native Codex start failed."
            }
        }
    }

    struct Target: Hashable, Sendable {
        let ticket: WatchID
        let revision: Int64
        let key: OpaqueID
        let attempt: OpaqueID
        let failure: Failure

        func action(using client: ChecklistClient, selected: @escaping @MainActor @Sendable () -> Bool) throws -> OwnerAction {
            try OwnerAction("task_handoff_prepare", project: ticket.project, subject: subject, fields: [
                "task_id": .string(ticket.id),
                "expected_revision": .integer(revision),
                "provider": .string("codex"),
                "attempt_id": .string(attempt.rawValue),
            ]) {
                guard await selected() else { throw WatchIssue.changed }
                let record = try await AgentTicket.read(ticket, using: client)
                try self.requireCurrent(CodexHandoff(id: ticket, record: record))
                guard await selected() else { throw WatchIssue.changed }
            }
        }

        func requireCurrent(_ handoff: CodexHandoff?) throws {
            guard handoff?.target == self, handoff?.sendReceipt == nil else { throw WatchIssue.changed }
        }

        func matchesScope(_ value: WatchValue) -> Bool {
            value["project_id"].string.opaqueID == ticket.project.opaqueID &&
                value["task_id"].string.opaqueID == ticket.id.opaqueID &&
                value["attempt_id"].string.opaqueID == attempt
        }

        var journalScope: DraftScope {
            DraftScope(projectID: ticket.project, form: "task_handoff_prepare:" + subject)
        }

        private var subject: String {
            let fields = [ticket.id, String(revision), key.rawValue, attempt.rawValue, failure.rawValue]
            return Data(fields.map { "\($0.utf8.count):\($0)" }.joined().utf8).ownerDigest
        }
    }

    struct SendReceipt: Sendable {
        let id: UUID
        let preparation: UUID
        let thread: UUID

        init?(_ receipt: WatchValue, for target: Target) {
            guard receipt["state"].string == "sent", target.matchesScope(receipt),
                  let id = receipt["receipt_id"].string.flatMap(UUID.init(uuidString:)),
                  let preparation = receipt["preparation_id"].string.flatMap(UUID.init(uuidString:)), id != preparation,
                  let thread = receipt["thread_id"].string.flatMap(UUID.init(uuidString:)) else { return nil }
            self.id = id
            self.preparation = preparation
            self.thread = thread
        }
    }

    let target: Target
    let sendReceipt: SendReceipt?

    init?(id: WatchID, record: WatchValue) {
        let projection = record["codex_handoff"]
        guard record["project_id"].string.opaqueID == id.project.opaqueID,
              record["id"].string.opaqueID == id.id.opaqueID,
              AgentTicket.open(record["status_category"].string), record["archived"].bool != true,
              record["trashed"].bool != true, let revision = try? record.requiredRevision(),
              let key = try? record.requiredText("key"), key.utf8.count <= 320,
              !key.utf8.contains(where: { $0 < 32 || $0 == 127 }),
              let attempt = try? projection.requiredText("attempt_id"),
              let failure = projection["state"].string.flatMap(Failure.init(rawValue:)) else { return nil }
        let target = Target(ticket: id, revision: revision, key: key.opaqueID, attempt: attempt.opaqueID, failure: failure)
        self.target = target
        let receipt = projection["owner_send_receipt"]
        if receipt == .null {
            sendReceipt = nil
        } else {
            guard let verified = SendReceipt(receipt, for: target) else { return nil }
            sendReceipt = verified
        }
    }
}

struct CodexComposerDraft {
    let target: CodexHandoff.Target
    let preparation: UUID
    let prompt: String

    init(result: OwnerResult, target: CodexHandoff.Target, origin: ServerOrigin) throws {
        guard case .committed(let id, let data) = result, let preparation = UUID(uuidString: id),
              target.matchesScope(data), data["provider"].string == "codex",
              data["revision"].integer == target.revision, data["key"].string.opaqueID == target.key,
              data["owner_send_required"].bool == true, data["claim_acquired"].bool == false,
              data["assignment_changed"].bool == false, data["thread_id"] == .null,
              data["started"] == .null || data["started"].bool == false else {
            throw ClientError.invalidResponse
        }
        let identifiers = [target.ticket.project, target.ticket.id]
        guard identifiers.allSatisfy({ value in
            !value.isEmpty && value != "." && value != ".." && !value.contains("/") && !value.contains("\\") &&
                !value.contains("%") && !value.utf8.contains { $0 < 32 || $0 == 127 }
        }), var link = URLComponents(string: origin.description) else { throw ClientError.invalidRequest }
        link.path = "/v1/projects/\(target.ticket.project)/tickets/\(target.ticket.id)"
        guard let ticketURL = link.url else { throw ClientError.invalidRequest }
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let selectors = try encoder.encode(["project_id": target.ticket.project, "task_id": target.ticket.id])
        self.target = target
        self.preparation = preparation
        prompt = """
            Use Checklist for ticket \(target.key.rawValue).
            Ticket link: \(ticketURL.absoluteString)
            Read this exact ticket and its project rules through Checklist.
            Attach this verified conversation using the Checklist MCP tool `session_attach_task` with these selectors:
            \(String(decoding: selectors, as: UTF8.self))
            Attachment leaves the ticket's claim and assignment unchanged.
            Checklist composer reference: \(preparation.uuidString.lowercased())
            """
    }

    func url(for current: CodexHandoff?) throws -> URL {
        try target.requireCurrent(current)
        var link = URLComponents()
        link.scheme = "codex"
        link.host = "threads"
        link.path = "/new"
        link.queryItems = [URLQueryItem(name: "prompt", value: prompt)]
        guard let url = link.url else { throw ClientError.invalidRequest }
        return url
    }
}
