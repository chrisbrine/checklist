import ChecklistOwner
import ChecklistTransport
import Foundation

package struct AgentComputerAction: Identifiable, Sendable {
    package enum Kind: Equatable, Sendable { case grantFull, revoke }

    package let id = UUID()
    package let client: ChecklistClient
    let computer: AgentRosterComputer
    let selection: AgentSelection
    let coverage: AgentCoverage
    let kind: Kind
    private let legacyReads: any LegacyAgentReads
    /// Keep the enrollment that the trusted client resolved for the selected session.
    package var expectedIssuer: String?

    package init(reads: any LegacyAgentReads, computer: AgentRosterComputer, selection: AgentSelection,
                 coverage: AgentCoverage, kind: Kind = .revoke) {
        client = reads.client
        legacyReads = reads
        self.computer = computer
        self.selection = selection
        self.coverage = coverage
        self.kind = kind
    }

    package struct Confirmed: Sendable {
        let scope: InstallationScope
        package let identity: String
    }

    package func confirm() async throws -> Confirmed {
        let scope = try await client.currentProjectScope(selection.projectID)
        return .init(scope: scope, identity: try await currentTarget(scope: scope))
    }

    package func send(_ confirmed: Confirmed) async throws -> OwnerResult {
        let command = try command(identity: confirmed.identity)
        let intent = try command.intent()
        let feature = try journalTarget(intent)
        do {
            let receipt = try await client.sendOwnerCommand(intent, feature: CommandFeature(scope: feature)) {
                try await verify(confirmed)
            }
            let result = try await OwnerResult.observe(receipt, feature: feature, using: client)
            return try await verified(result, command: command, feature: feature)
        } catch ClientError.outcomeUnknown(let id) {
            return .pending(id)
        }
    }

    // The signed revoke is global. Bind only its local journal link to the original selection.
    private func journalTarget(_ intent: OwnerIntent) throws -> DraftScope {
        guard kind == .revoke else { return intent.target }
        let selectionKey = [selection.projectID, coverage.grant(selection.projectID), selection.sessionID,
                            computer.id, computer.physicalComputerID, computer.legacyIssuer, computer.label]
        let digest = try JSONEncoder().encode(selectionKey).ownerDigest
        return .init(projectID: nil, form: intent.target.form + ":" + digest)
    }

    private func verify(_ confirmed: Confirmed) async throws {
        let identity = try await currentTarget(scope: confirmed.scope)
        guard identity.opaqueID == confirmed.identity.opaqueID else { throw WatchIssue.changed }
    }

    func pending(_ confirmed: Confirmed) async throws -> String? {
        guard try await client.currentProjectScope(selection.projectID) == confirmed.scope else { throw ClientError.stale }
        let intent = try command(identity: confirmed.identity).intent()
        guard let entry = try await client.featureCommand(for: journalTarget(intent)) else { return nil }
        if kind == .revoke {
            guard entry.content == nil, entry.arguments == intent.arguments else { throw ClientError.stale }
            try await verify(confirmed)
        }
        return entry.id
    }

    func recover(_ pending: String, confirmed: Confirmed) async throws -> OwnerResult {
        guard let original = try await self.pending(confirmed), original.opaqueID == pending.opaqueID else { throw ClientError.stale }
        let command = try command(identity: confirmed.identity)
        let feature = try journalTarget(command.intent())
        let result = try await OwnerResult.recoverFeature(original, target: feature, using: client)
        return try await verified(result, command: command, feature: feature)
    }

    private func verified(_ result: OwnerResult, command: AgentComputerCommand, feature: DraftScope) async throws -> OwnerResult {
        if case .committed(let id, let data) = result {
            try command.requireReceipt(data)
            try await client.retireFeature(feature, commandID: id)
        }
        return result
    }

    private func command(identity: String) throws -> AgentComputerCommand {
        switch kind {
        case .revoke: return .revoke(try .init(issuer: identity))
        case .grantFull: return .administer(try .grants(issuer: identity, capabilities: AgentCapabilities.full))
        }
    }

    private func currentTarget(scope: InstallationScope) async throws -> String {
        guard try await client.currentProjectScope(selection.projectID) == scope else { throw ClientError.stale }
        let target = try await identity(scope: scope)
        try await verifyOverview()
        guard try await client.currentProjectScope(selection.projectID) == scope else { throw ClientError.stale }
        return target
    }

    private func identity(scope: InstallationScope) async throws -> String {
        let issuer = try await Self.issuer(reads: legacyReads, selection: selection, generation: coverage.grant(selection.projectID))
        if let expectedIssuer, issuer.opaqueID != expectedIssuer.opaqueID { throw WatchIssue.changed }
        guard issuer.opaqueID != scope.issuer.opaqueID else { throw ClientError.stale }
        return issuer
    }

    package static func issuer(reads: any LegacyAgentReads, selection: AgentSelection, generation: String?) async throws -> String {
        let lookup = AgentIssuerRead(reads: reads, selection: selection, generation: generation)
        return try await lookup.issuer(selection.computer)
    }

    private func verifyOverview() async throws {
        let reads = AgentRosterReads(client: client, windowID: id)
        do {
            let overview = try await reads.overview(selection, coverage: coverage)
            guard overview.computer.identity == computer.identity, overview.computer.label.opaqueID == computer.label.opaqueID,
                  overview.computer.legacyIssuer.opaqueID == computer.legacyIssuer.opaqueID,
                  overview.computer.physicalComputerID.opaqueID == computer.physicalComputerID.opaqueID else {
                throw WatchIssue.changed
            }
        } catch let error as ClientError where error.isUnavailableProjection && computer.legacyIssuer != nil { }
    }
}

private enum AgentComputerCommand {
    case revoke(MachineRevocation)
    case administer(MachineAdministration)

    func intent() throws -> OwnerIntent {
        switch self {
        case .revoke(let command): try command.intent()
        case .administer(let command): try command.intent()
        }
    }

    func requireReceipt(_ data: WatchValue) throws {
        switch self {
        case .revoke(let command): try command.requireReceipt(data)
        case .administer(let command): try command.requireReceipt(data)
        }
    }
}
