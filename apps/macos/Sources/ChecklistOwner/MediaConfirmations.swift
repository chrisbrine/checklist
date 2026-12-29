import ChecklistTransport
import Foundation

package struct MediaDecisionConfirmation: Codable, Equatable, Sendable {
    package let disposition: String
    package let note: String
    package let winner: String?
    package var suggestion: String?

    package init(disposition: String, note: String, winner: String?, suggestion: String? = nil) {
        (self.disposition, self.note, self.winner, self.suggestion) = (disposition, note, winner, suggestion)
    }
    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.disposition == rhs.disposition && lhs.note == rhs.note && lhs.winner.opaqueID == rhs.winner.opaqueID && lhs.suggestion == rhs.suggestion
    }

    package func action(review: MediaReview, inspected: MediaInspection?, client: ChecklistClient) throws -> OwnerAction {
        try review.action(for: self, inspected: inspected, client: client)
    }

    @MainActor func send(review: MediaReview, inspected: MediaInspection?, using client: ChecklistClient) async throws -> OwnerResult {
        let action = try action(review: review, inspected: inspected, client: client)
        let scope = try await client.currentScope()
        return try await MediaDecisionHistory.record(review, scope: scope, using: client) {
            try await action.send(using: client, scope: scope, feature: .init(
                scope: MediaFeature.decision.scope(for: review.entry), content: JSONEncoder().encode(self)))
        }
    }

    static func consume(_ result: OwnerResult, for entry: InboxEntry, using client: ChecklistClient) async throws {
        guard case .committed = result else { throw ClientError.stale }
        let publication = MediaFeature.publication.scope(for: entry)
        if let link = try await client.featureCommand(for: publication), let content = link.content,
           try JSONDecoder().decode(MediaPublicationConfirmation.self, from: content).item.opaqueID == entry.id.id.opaqueID {
            try await client.retireFeature(publication, commandID: link.id)
        }
        try await client.retireFeature(MediaFeature.decision.scope(for: entry), commandID: result.id)
    }
}

struct MediaContextConfirmation: Codable, Equatable, Sendable {
    enum Action: String, Codable, Sendable {
        case approve = "media_context_approve"
        case reconcile = "media_context_reconcile"
    }

    let kind: Action
    let reason: String?
    private let digest: String

    init(_ kind: Action, review: MediaReview, reason: String? = nil) throws {
        self.kind = kind
        self.reason = reason?.trimmingCharacters(in: .whitespacesAndNewlines)
        digest = try Self.digest(kind, review: review)
    }

    private static func digest(_ kind: Action, review: MediaReview) throws -> String {
        let scope = kind == .approve ? [review.round["project_context_approval"]] :
            [review.round["attention"], review.round["attention_sources"]]
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let roundFields = review.fence.ownerFields(["round_id", "expected_revision", "observed_context_token"])
        return try encoder.encode([.object(roundFields)] + scope).ownerDigest
    }

    func action(review: MediaReview, client: ChecklistClient) throws -> OwnerAction {
        guard try matches(review) else { throw WatchIssue.changed }
        switch kind {
        case .approve: return try review.approveContext(client: client)
        case .reconcile: return try review.reconcileContext(reason: reason ?? "", client: client)
        }
    }

    func send(review: MediaReview, using client: ChecklistClient) async throws -> OwnerResult {
        let target = MediaFeature.context.scope(for: review.entry)
        return try await action(review: review, client: client).send(using: client, scope: client.currentScope(),
                                        feature: .init(scope: target, content: JSONEncoder().encode(self)))
    }

    func retry(_ id: String, review: MediaReview, using client: ChecklistClient) async throws -> OwnerResult {
        try await action(review: review, client: client).retry(id, using: client, scope: client.currentScope(),
                                                             feature: MediaFeature.context.scope(for: review.entry))
    }

    private func matches(_ review: MediaReview) throws -> Bool {
        try Self.digest(kind, review: review) == digest
    }

    func recoverMissingReceipt(_ id: String, review: MediaReview, using client: ChecklistClient) async throws -> OwnerResult? {
        guard try !matches(review) else { return .pending(id) }
        let scope = MediaFeature.context.scope(for: review.entry)
        // Look again after reading the changed round in case the old action produced that change.
        guard let receipt = try await client.recoverCommand(id, retiringSuperseded: scope) else { return nil }
        return try await OwnerResult.observe(receipt, feature: scope, using: client)
    }
}

package enum MediaFeature: String {
    case publication, decision, context

    package func scope(for entry: InboxEntry) -> DraftScope {
        let subject = self == .decision ? entry.id.id : entry.record["round_id"].string ?? ""
        return scope(project: entry.id.project, subject: subject)
    }

    func scope(project: String?, subject: String) -> DraftScope {
        .init(projectID: project, form: "media:\(rawValue):" + Data(subject.utf8).ownerDigest)
    }
}
