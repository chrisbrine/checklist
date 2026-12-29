import ChecklistOwner
import ChecklistTransport
import Foundation

package struct WorkReviewTransactions: Sendable {
    package let read: WorkReviewRead

    package init(read: WorkReviewRead) {
        self.read = read
    }

    private var ownerDraft: DraftScope {
        .init(projectID: read.ticket.project, form: "ticket-work:" + Data(read.ticket.id.utf8).ownerDigest)
    }

    package struct Pending: Sendable {
        package let id: String
        package let command: Command

        package var method: String { command.method }
    }

    package struct Command: Codable, Sendable {
        package let method: String
        package let attempt: String?
        package var policyRevision: Int64? = nil
    }

    package enum Result: Sendable {
        case pending(Pending)
        case applied(String)
        case observed(String)
    }

    package func pending() async throws -> Pending? {
        guard let item = try await read.client.featureCommand(for: ownerDraft), let data = item.content
        else { return nil }
        if let command = try? JSONDecoder().decode(Command.self, from: data) {
            return Pending(id: item.id, command: command)
        }
        guard let method = String(data: data, encoding: .utf8) else { throw ClientError.invalidResponse }
        return Pending(id: item.id, command: .init(method: method, attempt: nil))
    }

    package func credential(on snapshot: WorkReviewSnapshot) async throws -> WorkCredential? {
        guard let stored = try await claimRecord(), let credential = stored.credential,
              snapshot.activeAttempt.opaqueID == credential.attempt.opaqueID else { return nil }
        return credential
    }

    package func originalClaim(on snapshot: WorkReviewSnapshot) async throws -> WorkOriginalClaim? {
        guard let attempt = snapshot.activeWorkAttempt, let original = try await claimRecord()?.original,
              original.matches(attempt) else { return nil }
        return original
    }

    private func claimRecord() async throws -> StoredCredential? {
        guard let data = try await read.client.draft(for: ownerDraft) else { return nil }
        let stored = try JSONDecoder().decode(StoredCredential.self, from: data)
        guard try await read.scope() == stored.scope else { throw ClientError.stale }
        return stored
    }

    func decisionDraft(for credential: WorkCredential) async throws -> String {
        try await decisionRecord(for: credential).decision ?? ""
    }

    func saveDecision(_ text: String, for credential: WorkCredential) async throws {
        guard text.utf8.count <= 64_000 else { throw ClientError.invalidRequest }
        var record = try await decisionRecord(for: credential)
        try Task.checkCancellation()
        record.decision = text
        try await read.client.saveDraft(JSONEncoder().encode(record), target: ownerDraft)
    }

    private func decisionRecord(for credential: WorkCredential) async throws -> StoredCredential {
        guard let record = try await claimRecord(), record.credential == credential else { throw ClientError.stale }
        return record
    }

    package func run(_ operation: WorkReviewCommand, snapshot: WorkReviewSnapshot) async throws -> Result {
        let scope = try await read.scope()
        if let pending = try await pending() { return .pending(pending) }
        if case .claimRecovery(_, let original) = operation {
            guard try await originalClaim(on: snapshot)?.command.opaqueID == original.command.opaqueID
            else { throw ClientError.stale }
        }
        let direction = operation.needsDirection ? try await read.direction() : nil
        let fields = try operation.fields(snapshot: snapshot, direction: direction)
        let action = try OwnerAction(operation.method, project: read.ticket.project, subject: read.ticket.id, fields: fields) {
            try await operation.verify(snapshot: snapshot, using: read)
        }
        let command = Command(method: operation.method, attempt: fields["attempt_id"]?.string,
                              policyRevision: fields["policy_revision"]?.integer)
        let feature = CommandFeature(scope: ownerDraft, content: try JSONEncoder().encode(command))
        do {
            let receipt = try await action.submit(using: read.client, scope: scope, feature: feature)
            return try await finish(receipt, command: command, scope: scope)
        } catch ClientError.outcomeUnknown(let id) {
            return .pending(Pending(id: id, command: command))
        }
    }

    package func recover(_ pending: Pending) async throws -> Result {
        let scope = try await read.scope()
        guard let receipt = try await read.client.recoverCommand(pending.id) else { return .pending(pending) }
        return try await finish(receipt, command: pending.command, scope: scope)
    }

    private func finish(_ receipt: CommandReceipt, command: Command, scope: InstallationScope) async throws -> Result {
        guard try await read.scope() == scope else { throw ClientError.stale }
        if let message = try WorkCommandMessage.refusal(receipt, command: command) {
            try await read.client.retireFeature(ownerDraft, commandID: receipt.id)
            return .observed(message)
        }
        switch try await OwnerResult.observe(receipt, feature: ownerDraft, using: read.client) {
        case .pending(let id):
            return .pending(Pending(id: id, command: command))
        case .committed(let id, let reply):
            let updated = try await confirmation(reply, command: command, id: id, scope: scope)
            let dropCredential = ["work_release", "work_submit"].contains(command.method)
            try await read.client.retireFeature(ownerDraft, commandID: id, removeDraft: dropCredential)
            return .applied(updated)
        }
    }

    private func confirmation(_ reply: WatchValue, command: Command, id: String, scope: InstallationScope) async throws -> String {
        switch command.method {
        case "work_claim":
            return try await saveOriginalClaim(reply, id: id, scope: scope)
        case "work_claim_recover":
            return try await rotateClaim(reply, id: id, attempt: command.attempt, scope: scope)
        case "work_recover":
            guard command.attempt != nil else { return "The legacy recovery command has a receipt. Reopen the attempt to check closure." }
            return try WorkCommandMessage.closure(reply, ticket: read.ticket, attempt: command.attempt)
        case "work_release":
            return try WorkCommandMessage.release(reply, ticket: read.ticket)
        case "policy_acknowledge" where command.attempt != nil:
            return try WorkCommandMessage.policy(reply, ticket: read.ticket, command: command)
        default:
            return Self.confirmations[command.method] ?? "Change committed."
        }
    }

    private func saveOriginalClaim(_ reply: WatchValue, id: String, scope: InstallationScope) async throws -> String {
        guard let original = WorkOriginalClaim(reply, command: id, ticket: read.ticket),
              original.phase == "implementation" else { throw ClientError.invalidResponse }
        let preserved = try await claimRecord()?.credential(from: id)
        let credential = WorkCredential(reply, ticket: read.ticket) ?? preserved
        let record = StoredCredential(scope: scope, credential: credential, original: original,
                                      credentialCommand: credential == nil ? nil : id)
        try await read.client.saveDraft(JSONEncoder().encode(record), target: ownerDraft)
        return credential == nil ? "Claim committed. Recover its current credential to continue." : "Your work started."
    }

    private func rotateClaim(_ reply: WatchValue, id: String, attempt: String?, scope: InstallationScope) async throws -> String {
        guard var record = try await claimRecord(), record.scope == scope, let original = record.original,
              original.attempt.opaqueID == attempt.opaqueID, reply["id"].string.opaqueID == original.attempt.opaqueID
        else { throw ClientError.stale }
        guard reply["project_id"].string.opaqueID == read.ticket.project.opaqueID,
              reply["task_id"].string.opaqueID == read.ticket.id.opaqueID, reply["state"].string == "active",
              reply["revision"].integer.map({ $0 > 0 }) == true else { throw ClientError.invalidResponse }
        if let credential = WorkCredential(reply, ticket: read.ticket, recoveredPhase: original.phase,
                                           recoveredPolicy: original.policy) {
            record.credential = credential
            record.credentialCommand = id
        } else {
            guard reply["claim_token"] == .null else { throw ClientError.invalidResponse }
            record.credential = record.credential(from: id)
        }
        try await read.client.saveDraft(JSONEncoder().encode(record), target: ownerDraft)
        return record.credential == nil ? "Recovery committed. Request a new credential to continue." : "Claim credential recovered."
    }

    private static let confirmations = [
        "work_checkpoint": "Checkpoint recorded.",
        "work_submit": "Evidence submitted.",
        "finding_waive": "Owner waiver recorded.",
        "review_request": "Review requested.",
        "policy_acknowledge": "Review rules acknowledged.",
        "task_complete": "Ticket completed.",
    ]

    private struct StoredCredential: Codable {
        let scope: InstallationScope
        var credential: WorkCredential?
        var original: WorkOriginalClaim?
        var credentialCommand: String?
        var decision: String? = nil

        func credential(from command: String) -> WorkCredential? {
            credentialCommand.opaqueID == command.opaqueID ? credential : nil
        }
    }
}
