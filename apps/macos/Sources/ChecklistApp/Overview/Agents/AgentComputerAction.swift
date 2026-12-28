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
    /// A shared roster names a particular enrollment, even when several use the same computer.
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
        let feature = kind == .revoke ? nil : CommandFeature(scope: intent.target)
        do {
            let receipt = try await client.sendOwnerCommand(intent, feature: feature) {
                let identity = try await currentTarget(scope: confirmed.scope)
                guard identity.opaqueID == confirmed.identity.opaqueID else { throw WatchIssue.changed }
            }
            let result = try await OwnerResult.observe(receipt, feature: feature?.scope, using: client)
            return try await verified(result, command: command, feature: feature?.scope)
        } catch ClientError.outcomeUnknown(let id) {
            return .pending(id)
        }
    }

    func pending(_ confirmed: Confirmed) async throws -> String? {
        guard kind != .revoke else { return nil }
        guard try await client.currentProjectScope(selection.projectID) == confirmed.scope else { throw ClientError.stale }
        let intent = try command(identity: confirmed.identity).intent()
        return try await client.featureCommand(for: intent.target)?.id
    }

    func recover(_ pending: String, confirmed: Confirmed) async throws -> OwnerResult {
        guard try await client.currentProjectScope(selection.projectID) == confirmed.scope else { throw ClientError.stale }
        let command = try command(identity: confirmed.identity)
        if kind == .revoke {
            let result = try await OwnerResult.recover(pending, project: nil, using: client, scope: confirmed.scope)
            return try await verified(result, command: command, feature: nil)
        }
        let feature = try command.intent().target
        guard let original = try await self.pending(confirmed), original.opaqueID == pending.opaqueID else { throw ClientError.stale }
        let result = try await OwnerResult.recoverFeature(pending, target: feature, using: client)
        return try await verified(result, command: command, feature: feature)
    }

    private func verified(_ result: OwnerResult, command: AgentComputerCommand, feature: DraftScope?) async throws -> OwnerResult {
        if case .committed(let id, let data) = result {
            try command.requireReceipt(data)
            if let feature { try await client.retireFeature(feature, commandID: id) }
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
