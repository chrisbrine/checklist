import ChecklistCapture
import ChecklistOwner
import ChecklistTransport
import Foundation

struct DetailFilesDraft: Codable, Sendable {
    struct Settled: Codable, Sendable {
        let file: StagedTicketAttachment
        let command: String
    }

    var files: [StagedTicketAttachment] = []
    var locked: UUID?
    var settled: [Settled] = []

    static func target(on ticket: WatchID) -> DraftScope {
        .init(projectID: ticket.project, form: "detail-files:" + Data(ticket.id.utf8).ownerDigest)
    }

    static func read(_ client: ChecklistClient, ticket: WatchID) async throws -> Self {
        guard let data = try await client.draft(for: target(on: ticket)) else { return Self() }
        return try JSONDecoder().decode(Self.self, from: data)
    }

    func write(_ client: ChecklistClient, ticket: WatchID) async throws {
        try await client.saveDraft(JSONEncoder().encode(self), target: Self.target(on: ticket))
    }
}

/// One editable draft for a given form and authentication scope,
/// even when the owner has opened the ticket in multiple workspace windows.
@MainActor
struct DetailDraftLease {
    private struct Target: Hashable {
        let scope: InstallationScope
        let draft: DraftScope
    }

    private static var open: [Target: UUID] = [:]
    private let target: Target
    private let token: UUID

    var scope: InstallationScope { target.scope }

    static func acquire(scope: InstallationScope, draft: DraftScope) -> Self? {
        let target = Target(scope: scope, draft: draft)
        guard open[target] == nil else { return nil }
        let token = UUID()
        open[target] = token
        return Self(target: target, token: token)
    }

    func release() {
        if Self.open[target] == token { Self.open[target] = nil }
    }
}
