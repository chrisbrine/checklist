import ChecklistTransport
import ChecklistWatchCore
import Foundation

/// The signed intent is global. Only the owner's local journal retains the original selection.
struct RevocationTarget: Codable, Sendable {
    let project: String
    let grant: String?
    let session: String
    let computer: String
    let physicalID: String?
    let legacyIssuer: String?
    let label: String

    init(_ action: AgentComputerAction) {
        project = action.selection.projectID
        grant = action.coverage.grant(project)
        session = action.selection.sessionID
        computer = action.computer.id
        physicalID = action.computer.physicalComputerID
        legacyIssuer = action.computer.legacyIssuer
        label = action.computer.label
    }

    func feature(_ intent: OwnerIntent) throws -> CommandFeature {
        // Keep the original key so a still-verifiable sheet can find older entries without content.
        let key = [project, grant, session, computer, physicalID, legacyIssuer, label]
        let digest = try JSONEncoder().encode(key).ownerDigest
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        return try .init(scope: .init(projectID: nil, form: intent.target.form + ":" + digest), content: encoder.encode(self))
    }

    func command(method: String, arguments: Data, scope: DraftScope, owner: InstallationScope) throws -> MachineRevocation {
        let fields = try JSONDecoder().decode([String: String].self, from: arguments)
        guard let issuer = fields["issuer_id"], issuer.opaqueID != owner.issuer.opaqueID else { throw ClientError.stale }
        let command = try MachineRevocation(issuer: issuer)
        let intent = try command.intent()
        guard method == intent.method, arguments == intent.arguments,
              try feature(intent).scope == scope else { throw ClientError.stale }
        return command
    }
}

struct RevocationGrant: Hashable {
    let clientID: ObjectIdentifier
    let project: OpaqueID
    let generation: String

    @MainActor init?(_ watcher: WatchModel) {
        guard watcher.status == .current, let client = watcher.client, let selected = watcher.selectedProject,
              let row = watcher.projects.value?.first(where: { $0.id == selected }),
              row.value["archived"].bool != true, let grant = row.value["grant_generation"].display,
              grant.isGeneration else { return nil }
        clientID = ObjectIdentifier(client)
        project = selected.project.opaqueID
        generation = grant
    }
}

/// A receipt check never resolves the computer again. Revocation removes its roster identity.
struct RevocationStatus {
    struct Refusal: Error {
        let message: String
    }

    static let changed = Notification.Name("ChecklistRevocationChanged")
    let id: String
    let label: String
    private let command: MachineRevocation
    private let feature: DraftScope
    private let owner: InstallationScope
    private let grant: RevocationGrant

    @MainActor static func available(in watcher: WatchModel) async throws -> [Self] {
        guard let grant = RevocationGrant(watcher), let client = watcher.client else { return [] }
        let owner = try await client.currentProjectScope(grant.project.rawValue)
        var rows = [Self]()
        for id in try await client.pendingCommandIDs(includeSettledFeatures: true) {
            try Task.checkCancellation()
            if let status = try? await load(id, client: client, owner: owner, grant: grant) {
                rows.append(status)
            }
        }
        // All rows came from the same installation and project grant.
        try await rows.first?.validate(watcher, client: client)
        return rows
    }

    private static func load(_ id: String, client: ChecklistClient, owner: InstallationScope,
                             grant: RevocationGrant) async throws -> Self? {
        guard let entry = try? await client.pendingFeature(for: id), entry.scope.form.hasPrefix("machine-revoke:"),
              let saved = try await client.featureCommand(for: entry.scope), saved.id.opaqueID == id.opaqueID,
              let content = saved.content, let target = try? JSONDecoder().decode(RevocationTarget.self, from: content),
              target.project.opaqueID == grant.project, target.grant == grant.generation else { return nil }
        let command = try target.command(method: entry.method, arguments: saved.arguments, scope: entry.scope, owner: owner)
        return Self(id: id, label: target.label, command: command, feature: entry.scope, owner: owner, grant: grant)
    }

    @MainActor private func validate(_ watcher: WatchModel, client: ChecklistClient) async throws {
        guard try await client.currentProjectScope(grant.project.rawValue) == owner, !Task.isCancelled,
              watcher.client === client, RevocationGrant(watcher) == grant else { throw ClientError.stale }
    }

    @MainActor func check(in watcher: WatchModel) async throws -> OwnerResult {
        guard let client = watcher.client else { throw ClientError.stale }
        try await validate(watcher, client: client)
        guard let original = try await Self.load(id, client: client, owner: owner, grant: grant),
              original.feature == feature else { throw ClientError.stale }
        try await validate(watcher, client: client)
        guard let receipt = try await client.recoverCommand(id) else { return .pending(id) }
        try await validate(watcher, client: client)
        let result: OwnerResult
        do {
            result = try await OwnerResult.observe(receipt, feature: feature, using: client)
        } catch let error as ClientError where receipt.outcome == "rejected" || receipt.outcome == "failed" {
            try await validate(watcher, client: client)
            throw Refusal(message: computerActionIssue(error))
        }
        if case .committed(_, let data) = result {
            try command.requireReceipt(data)
            try await client.retireFeature(feature, commandID: id)
            try await validate(watcher, client: client)
        }
        return result
    }
}
