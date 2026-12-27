import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package struct WorkAttemptTarget: Equatable, Sendable {
    package let id: OpaqueID
    package let revision: Int64
    package let phase: String
    package let state: String
    let sessionID: OpaqueID?
    let parentID: OpaqueID?
    let request: OpaqueID?
    let manifest: OpaqueID?
    let gate: String?

    init?(_ row: WatchValue, ticket: WatchID) {
        guard OwnerTicketContext.contains(row, on: ticket), let id = row.identifier("id"),
              let revision = row["revision"].integer, revision > 0,
              let phase = row.identifier("phase"), let state = row.identifier("state") else { return nil }
        self.id = id.opaqueID
        self.revision = revision
        self.phase = phase
        self.state = state
        sessionID = row.identifier("session_id").opaqueID
        parentID = row.identifier("parent_attempt_id").opaqueID
        request = row.identifier("review_request_id").opaqueID
        manifest = row.identifier("manifest_id").opaqueID
        gate = row.identifier("gate")
    }

    var isOwnerCandidate: Bool { state == "active" && sessionID == nil && parentID == nil }

    func closureFields(on snapshot: WorkReviewSnapshot, ticketRevision: Int64) throws -> [String: WatchValue] {
        guard snapshot.workAttempt(id) == self,
              state == "released" || (state == "active" && id == snapshot.activeAttempt.opaqueID)
        else { throw ClientError.stale }
        var fields = fields(ticketRevision: ticketRevision)
        fields["action"] = .string("confirm_stopped_revoke")
        fields["reason"] = .string("Check trusted native closure evidence")
        return fields
    }

    func fields(ticketRevision: Int64) -> [String: WatchValue] {
        ["attempt_id": .string(id.rawValue), "expected_revision": .integer(ticketRevision),
         "expected_attempt_revision": .integer(revision)]
    }
}

extension WorkReviewSnapshot {
    package var activeWorkAttempt: WorkAttemptTarget? { activeAttempt.opaqueID.flatMap(workAttempt) }

    package func workAttempt(_ id: OpaqueID) -> WorkAttemptTarget? {
        let matches = rows("attempts").filter { $0["id"].string.opaqueID == id }
        guard matches.count == 1 else { return nil }
        return WorkAttemptTarget(matches[0], ticket: ticket)
    }

    package func pendingPolicy(for credential: WorkCredential) -> Int64? {
        guard let attempt = activeWorkAttempt, attempt.isOwnerCandidate, attempt.phase == "implementation",
              credential.phase == attempt.phase, credential.attempt.opaqueID == attempt.id,
              let version = task["pending_policy_revision"].integer, version > 0 else { return nil }
        return version
    }

    package func canReleasePriorReview(_ credential: WorkCredential) -> Bool {
        guard let attempt = activeWorkAttempt, attempt.isOwnerCandidate, attempt.phase == "review",
              credential.phase == "review", credential.attempt.opaqueID == attempt.id else { return false }
        return attempt.request != nil && attempt.manifest != nil && attempt.gate != nil
    }
}

extension WorkReviewRead {
    func verify(_ target: WorkAttemptTarget, ticketRevision: Int64) async throws {
        let query = OwnerTicketContextQuery(ticket: ticket, revision: ticketRevision)
        var cursor: String?
        var seen = Set<OpaqueID>()
        repeat {
            guard let page = try await query.read(using: client, cursor: cursor, fresh: true) else {
                throw WorkRouteUnavailable()
            }
            try Task.checkCancellation()
            let matches = page.rows("attempts").filter { $0["id"].string.opaqueID == target.id }
            if let row = matches.first {
                guard matches.count == 1, WorkAttemptTarget(row, ticket: ticket) == target else { throw ClientError.stale }
                return
            }
            cursor = page.next
            guard cursor.opaqueID.map({ seen.insert($0).inserted }) != false else { throw ClientError.invalidResponse }
        } while cursor != nil
        throw ClientError.stale
    }
}

struct WorkRouteUnavailable: Error {}

package struct WorkOriginalClaim: Codable, Sendable {
    let command: String
    let attempt: String
    let phase: String
    let policy: WatchValue

    init?(_ reply: WatchValue, command: String, ticket: WatchID) {
        guard UUID(uuidString: command) != nil, OwnerTicketContext.contains(reply, on: ticket),
              let attempt = reply.identifier("id"), let phase = reply.identifier("phase"),
              ["implementation", "review"].contains(phase), reply["state"].string == "active",
              reply["task"]["active_attempt_id"].string.opaqueID == attempt.opaqueID,
              reply["task"]["id"].string.opaqueID == ticket.id.opaqueID,
              reply["task"]["project_id"].string.opaqueID == ticket.project.opaqueID else { return nil }
        self.command = command
        self.attempt = attempt
        self.phase = phase
        policy = reply["policy_snapshot"]
    }

    package func matches(_ target: WorkAttemptTarget) -> Bool {
        target.isOwnerCandidate && target.id == attempt.opaqueID && target.phase == phase
    }

    func fields(on snapshot: WorkReviewSnapshot, for target: WorkAttemptTarget,
                ticketRevision: Int64) throws -> [String: WatchValue] {
        guard matches(target), snapshot.activeWorkAttempt == target else { throw ClientError.stale }
        var fields = target.fields(ticketRevision: ticketRevision)
        fields["original_command_id"] = .string(command)
        return fields
    }
}
