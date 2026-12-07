import ChecklistOwner
import ChecklistTransport
import Foundation

enum WorkReviewCommand: Sendable {
    case start(policyRevision: Int64)
    case checkpoint(WorkCredential, progress: String)
    case release(WorkCredential, reason: String)
    case evidence(WorkCredential, WorkSubmission)
    case acknowledge(String)
    case complete(accepted: [String]?)
    case review(ReviewRequestDraft)
    case waive(FindingWaiver)
    case recover(RecoveryObservation)

    var method: String {
        switch self {
        case .start: "work_claim"
        case .checkpoint: "work_checkpoint"
        case .release: "work_release"
        case .evidence: "work_submit"
        case .acknowledge: "policy_acknowledge"
        case .complete: "task_complete"
        case .review: "review_request"
        case .waive: "finding_waive"
        case .recover: "work_recover"
        }
    }

    var needsDirection: Bool {
        switch self {
        case .checkpoint, .release, .evidence, .complete: true
        default: false
        }
    }

    func fields(snapshot: WorkReviewSnapshot, direction: String?) throws -> [String: WatchValue] {
        guard snapshot.exactTicket, !snapshot.isClosed, let revision = snapshot.revision, revision > 0 else {
            throw ClientError.stale
        }
        var fields = try parameters(snapshot, revision: revision)
        if needsDirection {
            guard let direction, !direction.isEmpty else { throw ClientError.stale }
            fields["direction_cursor"] = .string(direction)
        }
        if method != "finding_waive" { fields["task_id"] = .string(snapshot.ticket.id) }
        return fields
    }

    private func parameters(_ snapshot: WorkReviewSnapshot, revision: Int64) throws -> [String: WatchValue] {
        switch self {
        case .start(let policy):
            return try start(snapshot, revision: revision, policy: policy)
        case .checkpoint(let credential, let progress):
            var fields = try credential.fields(snapshot, implementation: true)
            fields["progress"] = try writeText(progress, limit: 32_000)
            return fields
        case .release(let credential, let reason):
            var fields = try credential.fields(snapshot)
            fields["reason"] = try writeText(reason, limit: 4_000)
            fields["continuation"] = .string(credential.phase == "review" ? "review" : "queue")
            return fields
        case .evidence(let credential, let submission):
            var fields = try credential.fields(snapshot, implementation: true)
            fields["acceptance_revision"] = .integer(snapshot.task["acceptance_revision"].integer ?? 1)
            fields["evidence_manifest"] = try submission.evidence(snapshot, credential: credential)
            return fields
        case .acknowledge(let reason):
            return try acknowledge(snapshot, revision: revision, reason: reason)
        case .complete(let accepted):
            return try complete(snapshot, revision: revision, accepted: accepted)
        case .review(let draft):
            return try draft.fields(snapshot, revision: revision)
        case .waive(let draft):
            return try draft.fields(snapshot)
        case .recover(let observation):
            return try observation.fields(snapshot, revision: revision)
        }
    }

    private func start(_ snapshot: WorkReviewSnapshot, revision: Int64, policy: Int64) throws -> [String: WatchValue] {
        guard snapshot.canStart, policy > 0 else { throw ClientError.stale }
        return ["expected_revision": .integer(revision), "phase": .string("implementation"),
                "policy_revision": .integer(policy)]
    }

    private func acknowledge(_ snapshot: WorkReviewSnapshot, revision: Int64, reason: String) throws -> [String: WatchValue] {
        guard snapshot.canAcknowledge else { throw ClientError.stale }
        return ["expected_revision": .integer(revision), "reason": try writeText(reason, limit: 2_000)]
    }

    private func complete(_ snapshot: WorkReviewSnapshot, revision: Int64, accepted: [String]?) throws -> [String: WatchValue] {
        guard snapshot.activeAttempt == nil, let manifest = snapshot.manifest else { throw ClientError.stale }
        var fields: [String: WatchValue] = ["expected_revision": .integer(revision), "current_manifest_id": .string(manifest)]
        fields["accepted_verdict_ids"] = accepted.map { .array($0.map(WatchValue.string)) }
        return fields
    }

    func verify(snapshot: WorkReviewSnapshot, using read: WorkReviewRead) async throws {
        let current = try await read.task()
        guard current["revision"].integer == snapshot.revision,
              current["active_attempt_id"] == snapshot.task["active_attempt_id"],
              current["current_manifest_id"] == snapshot.task["current_manifest_id"]
        else { throw ClientError.stale }
        switch self {
        case .start(let expectedPolicy):
            let policy = try await read.policy()
            guard policy["revision"].integer == expectedPolicy else { throw ClientError.stale }
        case .evidence(_, .files(let selected)):
            let basis = Set(try await read.allArtifacts())
            guard Set(selected).isSubset(of: basis) else { throw ClientError.integrity }
        case .review(let draft):
            try await draft.verify(using: read)
        case .recover(let observation):
            try await observation.verify(using: read)
        default: break
        }
    }
}

struct WorkCredential: Codable, Equatable, Sendable {
    let attempt: String
    let phase: String
    private let token: String
    let policy: WatchValue

    init?(_ value: WatchValue, ticket: WatchID) {
        guard let attempt = value.identifier("id"), let phase = value.identifier("phase"),
              value["state"].string == "active", ["implementation", "review"].contains(phase),
              value["project_id"].string.opaqueID == ticket.project.opaqueID,
              value["task_id"].string.opaqueID == ticket.id.opaqueID,
              let token = value["claim_token"].string, token.utf8.count == 64,
              token.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
        else { return nil }
        self.attempt = attempt
        self.phase = phase
        self.token = token
        policy = value["policy_snapshot"]
    }

    func fields(_ snapshot: WorkReviewSnapshot, implementation: Bool = false) throws -> [String: WatchValue] {
        guard snapshot.activeAttempt.opaqueID == attempt.opaqueID, !implementation || phase == "implementation" else {
            throw ClientError.stale
        }
        return ["attempt_id": .string(attempt), "claim_token": .string(token)]
    }
}

enum WorkSubmission: Sendable {
    case files([WorkArtifact])
    case decision(String)

    func evidence(_ snapshot: WorkReviewSnapshot, credential: WorkCredential) throws -> WatchValue {
        switch self {
        case .files(let files):
            guard (1...1_000).contains(files.count), Set(files.map(\.id)).count == files.count else {
                throw ClientError.invalidRequest
            }
            return .object(["kind": .string("artifact"), "artifact_refs": .array(files.map(\.reference))])
        case .decision(let text):
            guard snapshot.canRecordDecision(policy: credential.policy) else { throw ClientError.stale }
            return .object(["kind": .string("decision"), "decision": .object(["text": try writeText(text, limit: 64_000)])])
        }
    }
}

func writeText(_ value: String, limit: Int) throws -> WatchValue {
    let text = value.workText
    guard !text.isEmpty, text.utf8.count <= limit else { throw ClientError.invalidRequest }
    return .string(text)
}
