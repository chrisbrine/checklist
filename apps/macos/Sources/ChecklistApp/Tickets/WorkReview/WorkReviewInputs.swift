import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package struct ReviewRequestDraft: Sendable {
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
package struct FindingWaiver: Sendable {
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

    func verify(snapshot: WorkReviewSnapshot, using read: WorkReviewRead) async throws {
        guard snapshot.canWaive(finding), let revision = snapshot.revision else { throw ClientError.stale }
        let query = OwnerTicketContextQuery(ticket: read.ticket, revision: revision)
        var cursor: String?
        var seen = Set<OpaqueID>()
        let id = finding["id"].string.opaqueID
        repeat {
            guard let page = try await query.read(using: read.client, cursor: cursor, fresh: true) else { break }
            try Task.checkCancellation()
            let matches = page.rows("findings").filter { $0["id"].string.opaqueID == id }
            if !matches.isEmpty {
                guard matches == [finding] else { throw ClientError.stale }
                return
            }
            guard page.next.opaqueID.map({ seen.insert($0).inserted }) != false else { throw ClientError.invalidResponse }
            cursor = page.next
        } while cursor != nil
        throw ClientError.stale
    }
}
