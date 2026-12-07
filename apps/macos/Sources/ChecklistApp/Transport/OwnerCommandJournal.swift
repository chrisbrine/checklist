import Foundation

struct Admission: Codable {
    let command_id: String
    let command_admission: String?

    func validate() throws {
        guard command_id.isWireUUID, command_id.dropFirst(14).first == "4",
              let command_admission, command_admission.isOpaqueHeader, command_admission.utf8.count <= 512 else {
            throw ClientError.invalidResponse
        }
    }
}

struct Journal: Codable {
    enum MediaDecisionReceipt: String, Codable {
        case awaitingLookup, committed, succeeded
    }

    struct Command: Codable {
        let admission: Admission
        let intent: OwnerIntent
        var feature: CommandFeature? = nil
        var settled: Bool? = nil
        var decisionReceipt: MediaDecisionReceipt? = nil

        var isLinkedMediaDecision: Bool { feature != nil && intent.method == "media_decide" }
        var hasTerminalReceipt: Bool { settled == true || decisionReceipt == .committed || decisionReceipt == .succeeded }
    }

    struct Draft: Codable {
        let target: DraftScope
        let content: Data
    }

    var commands: [Command] = []
    var drafts: [Draft] = []
}

public struct CommandFeature: Codable, Equatable, Sendable {
    public let scope: DraftScope
    public let content: Data?

    public init(scope: DraftScope, content: Data? = nil) {
        self.scope = scope
        self.content = content
    }
}

extension ChecklistClient {
    private func journalAccount(_ scope: InstallationScope) -> String {
        let fields = [scope.origin.description, scope.serverID, scope.incarnation, scope.authorityEpoch, scope.issuer, scope.issuerGeneration]
        return "journal:" + Data(fields.joined(separator: "\n").utf8).sha256
    }

    func journal(_ scope: InstallationScope) throws -> Journal {
        guard let data = try storage.read(journalAccount(scope)) else { return Journal() }
        return try JSONDecoder().decode(Journal.self, from: data)
    }

    func save(_ journal: Journal, scope: InstallationScope) throws {
        let data = try JSONEncoder().encode(journal)
        guard journal.commands.filter({ $0.settled != true }).count <= 16,
              journal.drafts.count <= 32, data.count <= 512 * 1024 else {
            throw ClientError.journalFull
        }
        try storage.write(data, to: journalAccount(scope))
    }

    public func saveDraft(_ content: Data, target: DraftScope) throws {
        try updateDraft(target) { _ in content }
    }

    package func updateDraft(_ target: DraftScope, _ transform: @Sendable (Data?) throws -> Data?) throws {
        try checkJournalTarget(target)
        guard let scope = binding?.scope, (1...512).contains(target.form.utf8.count) else {
            throw ClientError.pairingRequired
        }
        var value = try journal(scope)
        let updated = try transform(value.drafts.first { $0.target == target }?.content)
        value.drafts.removeAll { $0.target == target }
        if let updated { value.drafts.append(.init(target: target, content: updated)) }
        try save(value, scope: scope)
    }

    public func draft(for target: DraftScope) throws -> Data? {
        try checkJournalTarget(target)
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        return try journal(scope).drafts.first { $0.target == target }?.content
    }
}
