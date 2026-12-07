import ChecklistOwner
import ChecklistTransport
import Foundation

struct ReviewRequestDraft: Sendable {
    let manifest: String
    let gate: String
    let prior: WorkReviewRequest?
    let reason: String
    let reviewer: String?
    let supplemental: [WorkArtifact]

    func fields(_ snapshot: WorkReviewSnapshot, revision: Int64) throws -> [String: WatchValue] {
        guard snapshot.activeAttempt == nil, snapshot.manifest.opaqueID == manifest.opaqueID,
              gate != "human_approval", !gate.isEmpty else { throw ClientError.stale }
        var value: [String: WatchValue] = [
            "target_manifest_id": .string(manifest), "gate": .string(gate), "expected_revision": .integer(revision),
        ]
        if let prior {
            guard prior.canRetry, prior.gate == gate, prior.manifest == manifest.opaqueID else { throw ClientError.stale }
            value["supersedes_request_id"] = .string(prior.id.rawValue)
            value["reason"] = try writeText(reason, limit: 8_000)
        }
        if !supplemental.isEmpty {
            guard prior?.state == "evidence_requested" else { throw ClientError.stale }
            value["supplemental_evidence_refs"] = .array(supplemental.map(\.reference))
        }
        value["reviewer_session_id"] = reviewer.map(WatchValue.string)
        return value
    }

    func verify(using read: WorkReviewRead) async throws {
        if let prior {
            let actual = try await read.review(prior.id.rawValue, manifest: manifest)
            guard actual == prior else { throw ClientError.stale }
        }
        if !supplemental.isEmpty {
            guard Set(supplemental).isSubset(of: Set(try await read.allArtifacts())) else { throw ClientError.integrity }
        }
    }
}

struct FindingWaiver: Sendable {
    let finding: WatchValue
    let reason: String

    func fields(_ snapshot: WorkReviewSnapshot) throws -> [String: WatchValue] {
        guard snapshot.acceptsScopedRecord(finding), finding["task_id"].string.opaqueID == snapshot.ticket.id.opaqueID,
              finding["state"].string == "open" else {
            throw ClientError.stale
        }
        return ["finding_id": .string(try finding.requiredText("id")),
                "expected_revision": .integer(try finding.requiredRevision()),
                "reason": try writeText(reason, limit: 8_000)]
    }
}

struct RecoveryObservation: Sendable {
    let attempt: String
    let reason: String
    let process: String
    let registry: String
    let files: String
    let executions: [RecoveryExecution]

    func fields(_ snapshot: WorkReviewSnapshot, revision: Int64) throws -> [String: WatchValue] {
        guard snapshot.activeAttempt.opaqueID == attempt.opaqueID,
              executions.count <= 200, Set(executions.map(\.id)).count == executions.count
        else { throw ClientError.stale }
        return [
            "attempt_id": .string(attempt), "expected_revision": .integer(revision),
            "action": .string("confirm_stopped_revoke"), "reason": try writeText(reason, limit: 4_000),
            "observation_refs": .array([try writeText(process, limit: 1_024), try writeText(registry, limit: 1_024)]),
            "file_state_refs": .array([try writeText(files, limit: 1_024)]),
            "source_execution_ids": .array(executions.map { .string($0.id.rawValue) }),
            "expected_source_execution_revisions": .object(
                Dictionary(uniqueKeysWithValues: executions.map { ($0.id.rawValue, .integer($0.revision)) })
            ),
        ]
    }

    func verify(using read: WorkReviewRead) async throws {
        for execution in executions {
            let current = try await read.sourceExecution(execution.id.rawValue)
            guard RecoveryExecution(current, attempt: attempt) == execution else { throw ClientError.stale }
        }
    }
}

struct RecoveryExecution: Identifiable, Hashable, Sendable {
    let id: OpaqueID
    let revision: Int64
    let label: String

    init?(_ value: WatchValue, attempt: String) {
        guard value["attempt_id"].string.opaqueID == attempt.opaqueID,
              let identifier = value.identifier("id"), let revision = value["revision"].integer, revision > 0,
              ["queued", "running", "interrupted"].contains(value["state"].string ?? "") ||
                value["process_stop_unverified"].bool == true else { return nil }
        id = identifier.opaqueID
        self.revision = revision
        label = value.text("tool", "name") ?? identifier
    }
}
