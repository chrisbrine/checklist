import ChecklistOwner
import ChecklistTransport
import Foundation

package struct CodexHandoff: Sendable {
    package enum Failure: String, Hashable, Sendable {
        case unavailable, refused, failed

        var label: String {
            switch self {
            case .unavailable: "Native Codex start is unavailable."
            case .refused: "Native Codex start was refused."
            case .failed: "Native Codex start failed."
            }
        }
    }

    package struct Target: Hashable, Sendable {
        let ticketTarget: NativeTicketTarget
        var ticket: WatchID { ticketTarget.ticket }
        var revision: Int64 { ticketTarget.revision }
        var key: OpaqueID { ticketTarget.key }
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
                let record = try await NativeTicketTarget.read(ticket, using: client)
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

    package struct SendReceipt: Equatable, Sendable {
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

    package init?(id: WatchID, record: WatchValue) {
        let projection = record["codex_handoff"]
        guard let ticket = NativeTicketTarget(id: id, record: record),
              let attempt = try? projection.requiredText("attempt_id"),
              let failure = projection["state"].string.flatMap(Failure.init(rawValue:)) else { return nil }
        let target = Target(ticketTarget: ticket, attempt: attempt.opaqueID, failure: failure)
        self.target = target
        let receipt = projection["owner_send_receipt"]
        if receipt == .null {
            sendReceipt = nil
        } else {
            guard let verified = SendReceipt(receipt, for: target) else { return nil }
            sendReceipt = verified
        }
    }
    func sentThreadURL(for receipt: SendReceipt) throws -> URL {
        guard sendReceipt == receipt,
              let url = URL(string: "codex://threads/" + receipt.thread.uuidString.lowercased()) else {
            throw WatchIssue.changed
        }
        return url
    }
}

package struct CodexComposerDraft {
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
        self.target = target
        self.preparation = preparation
        prompt = try target.ticketTarget.instruction(origin: origin) +
            "\nUnsent composer draft: no session runs until you press Send in Codex." +
            "\nChecklist composer reference: \(preparation.uuidString.lowercased())"
    }

    func statusSummary(opened: UUID?) -> String {
        if opened == preparation {
            return "Unsent Codex draft opened. No session is running until you press Send in Codex."
        }
        return "Preparing or opening a draft starts no session. Press Send in Codex when the draft opens."
    }

    func instruction(for current: CodexHandoff?) throws -> String {
        try target.requireCurrent(current)
        return prompt
    }

    func url(for current: CodexHandoff?) throws -> URL {
        let instruction = try instruction(for: current)
        var link = URLComponents()
        link.scheme = "codex"
        link.host = "threads"
        link.path = "/new"
        link.queryItems = [URLQueryItem(name: "prompt", value: instruction)]
        guard let url = link.url else { throw ClientError.invalidRequest }
        return url
    }
}
