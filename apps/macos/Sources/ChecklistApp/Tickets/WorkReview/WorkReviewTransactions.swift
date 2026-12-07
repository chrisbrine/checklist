import ChecklistOwner
import ChecklistTransport
import Foundation

struct WorkReviewTransactions: Sendable {
    let read: WorkReviewRead

    private var ownerDraft: DraftScope {
        .init(projectID: read.ticket.project, form: "ticket-work:" + Data(read.ticket.id.utf8).ownerDigest)
    }

    struct Pending: Sendable {
        let id: String
        let method: String
    }

    enum Result: Sendable {
        case pending(Pending)
        case applied(String)
    }

    func pending() async throws -> Pending? {
        guard let item = try await read.client.featureCommand(for: ownerDraft),
              let data = item.content, let method = String(data: data, encoding: .utf8)
        else { return nil }
        return Pending(id: item.id, method: method)
    }

    func credential(on snapshot: WorkReviewSnapshot) async throws -> WorkCredential? {
        guard let data = try await read.client.draft(for: ownerDraft) else { return nil }
        let stored = try JSONDecoder().decode(StoredCredential.self, from: data)
        guard try await read.scope() == stored.scope, snapshot.activeAttempt.opaqueID == stored.credential.attempt.opaqueID
        else { return nil }
        return stored.credential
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
        let scope = try await read.scope()
        guard let data = try await read.client.draft(for: ownerDraft) else { throw ClientError.stale }
        let record = try JSONDecoder().decode(StoredCredential.self, from: data)
        guard record.scope == scope, record.credential == credential else { throw ClientError.stale }
        return record
    }

    func run(_ operation: WorkReviewCommand, snapshot: WorkReviewSnapshot) async throws -> Result {
        let scope = try await read.scope()
        if let pending = try await pending() { return .pending(pending) }
        let direction = operation.needsDirection ? try await read.direction() : nil
        let fields = try operation.fields(snapshot: snapshot, direction: direction)
        let action = try OwnerAction(operation.method, project: read.ticket.project, subject: read.ticket.id, fields: fields) {
            try await operation.verify(snapshot: snapshot, using: read)
        }
        let feature = CommandFeature(scope: ownerDraft, content: Data(operation.method.utf8))
        let result = try await action.send(using: read.client, scope: scope, feature: feature)
        return try await finish(result, method: operation.method, scope: scope)
    }

    func recover(_ pending: Pending) async throws -> Result {
        let scope = try await read.scope()
        let result = try await OwnerResult.recoverFeature(pending.id, target: ownerDraft, using: read.client)
        return try await finish(result, method: pending.method, scope: scope)
    }

    private func finish(_ result: OwnerResult, method: String, scope: InstallationScope) async throws -> Result {
        guard try await read.scope() == scope else { throw ClientError.stale }
        switch result {
        case .pending(let id):
            return .pending(Pending(id: id, method: method))
        case .committed(let id, let reply):
            let updated = try await updateCredential(reply, method: method, scope: scope)
            let dropCredential = ["work_release", "work_submit", "work_recover"].contains(method)
            try await read.client.retireFeature(ownerDraft, commandID: id, removeDraft: dropCredential)
            return .applied(updated)
        }
    }

    private func updateCredential(_ reply: WatchValue, method: String, scope: InstallationScope) async throws -> String {
        guard method == "work_claim" else { return Self.confirmations[method] ?? "Change committed." }
        guard let credential = WorkCredential(reply, ticket: read.ticket) else {
            return "Claim committed. This receipt did not supply the local claim credential."
        }
        // The installed owner's private journal isolates the capability by installation and project.
        let record = StoredCredential(scope: scope, credential: credential)
        try await read.client.saveDraft(JSONEncoder().encode(record), target: ownerDraft)
        return "Your work started."
    }

    private static let confirmations = [
        "work_checkpoint": "Checkpoint recorded.",
        "work_release": "Claim released.",
        "work_recover": "Stopped claim recovered.",
        "work_submit": "Evidence submitted.",
        "finding_waive": "Owner waiver recorded.",
        "review_request": "Review requested.",
        "policy_acknowledge": "Review rules acknowledged.",
        "task_complete": "Ticket completed.",
    ]

    private struct StoredCredential: Codable {
        let scope: InstallationScope
        let credential: WorkCredential
        var decision: String? = nil
    }
}
