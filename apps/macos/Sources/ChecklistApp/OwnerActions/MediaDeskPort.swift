import ChecklistStyle
import ChecklistTransport
import Foundation

/// What the desk of a round needs from the server and from this Mac. The model test replaces it.
@MainActor protocol MediaDeskPort: AnyObject, Sendable {
    /// The installation that the notes belong to.
    func scope() async throws -> InstallationScope?
    func header() async throws -> WatchValue
    func item(_ id: String) async throws -> WatchValue

    /// The notes and picks that the owner has not sent, by item.
    func notes() async throws -> [OpaqueID: WatchValue]
    /// Changes one item in the latest record, and no other.
    func save(_ row: WatchValue?, for item: OpaqueID) async throws

    /// The decision that this Mac sent for the item and has not settled.
    func sent(_ entry: InboxEntry) async throws -> MediaSentDecision?
    func receipt(_ sent: MediaSentDecision, _ entry: InboxEntry) async throws -> OwnerResult
    func send(_ choice: MediaDecisionConfirmation, _ review: MediaReview, inspected: MediaInspection?, retry: String?) async throws -> OwnerResult
    func settle(_ result: OwnerResult, _ entry: InboxEntry) async throws
    func clear(_ flag: MediaSuggestion, _ review: MediaReview) async throws
}

package struct MediaSentDecision: Equatable {
    package let id: String
    package let choice: MediaDecisionConfirmation?
}

/// The port of the app: this Mac's journal and the server.
@MainActor final class MediaClientPort: MediaDeskPort {
    /// The client sends one decision at a time. The next card waits for its turn.
    private static let turns = TakeTurns(1)
    private let client: ChecklistClient
    private let round: WatchID
    private var project: String { round.project }

    init(_ client: ChecklistClient, _ round: WatchID) {
        (self.client, self.round) = (client, round)
    }

    private var draft: DraftScope { .init(projectID: round.project, form: "media:local-decisions:" + Data(round.id.utf8).ownerDigest) }

    func scope() async throws -> InstallationScope? { try await client.currentProjectScope(project) }
    func header() async throws -> WatchValue { try await read("media_round_header", ["round_id": round.id]) }
    func item(_ id: String) async throws -> WatchValue { try await read("media_item_get", ["round_id": round.id, "item_id": id]) }

    /// Each read has a name of its own, because the same read of another card would end it. A change can end it too. Then it runs again.
    private func read(_ method: String, _ fields: [String: String]) async throws -> WatchValue {
        while true {
            do { return try await named { [client, project] in try await client.ownerQuery(method, project: project, fields: fields) } }
            catch is CancellationError where !Task.isCancelled { continue }
        }
    }

    private func named<Value>(_ work: () async throws -> Value) async throws -> Value {
        try await OwnerReadNamespace.$current.withValue(UUID().uuidString) { try await work() }
    }

    func notes() async throws -> [OpaqueID: WatchValue] { try Self.rows(try await client.draft(for: draft)) }

    func save(_ row: WatchValue?, for item: OpaqueID) async throws {
        try await client.updateDraft(draft) { data in
            var rows = try Self.rows(data)
            rows[item] = row
            return rows.isEmpty ? nil : try JSONEncoder().encode(rows)
        }
    }

    private nonisolated static func rows(_ data: Data?) throws -> [OpaqueID: WatchValue] {
        try data.map { try JSONDecoder().decode([OpaqueID: WatchValue].self, from: $0) } ?? [:]
    }

    func sent(_ entry: InboxEntry) async throws -> MediaSentDecision? {
        guard let link = try await client.featureCommand(for: MediaFeature.decision.scope(for: entry)) else { return nil }
        return .init(id: link.id, choice: try link.content.map { try JSONDecoder().decode(MediaDecisionConfirmation.self, from: $0) })
    }

    func receipt(_ sent: MediaSentDecision, _ entry: InboxEntry) async throws -> OwnerResult {
        try await OwnerResult.recoverDecision(sent.id, feature: MediaFeature.decision.scope(for: entry), using: client)
    }

    func send(_ choice: MediaDecisionConfirmation, _ review: MediaReview, inspected: MediaInspection?, retry: String?) async throws -> OwnerResult {
        try await named {
            guard let retry else { return try await Self.turns.take { try await choice.send(review: review, inspected: inspected, using: client) } }
            let scope = MediaFeature.decision.scope(for: review.entry)
            return try await OwnerResult.retryDecision(retry, feature: scope, using: client) {
                try await choice.action(review: review, inspected: inspected, client: client).retry(retry, using: client, scope: client.currentScope(), feature: scope)
            }
        }
    }

    func settle(_ result: OwnerResult, _ entry: InboxEntry) async throws {
        do { try await MediaDecisionConfirmation.consume(result, for: entry, using: client) } catch {
            // Another view can take the receipt at the same moment.
            guard try await sent(entry)?.id.opaqueID != result.id.opaqueID else { throw error }
        }
    }

    func clear(_ flag: MediaSuggestion, _ review: MediaReview) async throws { try await named { try await flag.clear(from: review, using: client) } }
}
