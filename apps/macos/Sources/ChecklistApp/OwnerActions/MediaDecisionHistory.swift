import ChecklistTransport
import Foundation

@MainActor package enum MediaDecisionHistory {
    struct Reference: Codable, Sendable {
        let project: String
        let item: String
        let round: String
        let target: String

        var scope: DraftScope { MediaFeature.decision.scope(project: project, subject: item) }
    }

    private static let index = DraftScope(projectID: nil, form: "media:decision-history")
    private static var recording = Set<InstallationScope>()

    static func record(_ review: MediaReview, scope: InstallationScope, using client: ChecklistClient,
                       send: () async throws -> OwnerResult) async throws -> OwnerResult {
        guard recording.insert(scope).inserted else { throw ClientError.stale }
        defer { recording.remove(scope) }
        let reference = Reference(project: try review.entry.requiredProject(), item: review.entry.id.id,
                                  round: review.roundID, target: review.targetID)
        var references = try await linkedReferences(using: client, includeRevoked: true)
        guard !references.contains(where: { $0.scope == reference.scope }) else { throw ClientError.stale }
        guard references.count < 32 else { throw ClientError.journalFull }
        references.append(reference)
        guard try await client.currentScope() == scope else { throw ClientError.stale }
        // Write only the lookup key before sending. The 5C journal still reserves the command after presence.
        try await client.saveDraft(JSONEncoder().encode(references), target: index)
        return try await send()
    }

    package static func entries(using client: ChecklistClient) async throws -> [InboxEntry] {
        try await linkedReferences(using: client, includeRevoked: false).map {
            InboxEntry(mediaReceipt: $0.project, round: $0.round, item: $0.item, target: $0.target)
        }
    }

    private static func linkedReferences(using client: ChecklistClient, includeRevoked: Bool) async throws -> [Reference] {
        let scope = try await client.currentScope()
        guard let data = try await client.draft(for: index) else { return [] }
        var linked: [Reference] = []
        for reference in try JSONDecoder().decode([Reference].self, from: data) {
            do {
                if try await client.featureCommand(for: reference.scope) != nil { linked.append(reference) }
            } catch ClientError.revoked {
                if includeRevoked { linked.append(reference) }
            }
        }
        guard try await client.currentScope() == scope else { throw ClientError.stale }
        return linked
    }
}
