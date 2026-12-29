import ChecklistOwner
import ChecklistTransport
import Foundation

package enum AdminJournalRecovery: Equatable, Sendable {
    case pending(String)
    case committed(String, WatchValue)
    case absent
}

package struct AdminPendingCommand<State: Sendable>: Sendable {
    package let id: String
    package let arguments: Data
    package let state: State
}

/// Scoped optimistic-CAS draft and feature-command journal shared by all Workspace admin desks.
package struct AdminJournal<State: Sendable>: Sendable {
    package let client: ChecklistClient
    package let scope: DraftScope
    private let encodeState: @Sendable (State) throws -> Data
    private let decodeState: @Sendable (Data) throws -> State

    package init(client: ChecklistClient, scope: DraftScope) where State: Codable {
        self.client = client
        self.scope = scope
        encodeState = { try JSONEncoder().encode($0) }
        decodeState = { try JSONDecoder().decode(State.self, from: $0) }
    }

    package init(raw client: ChecklistClient, scope: DraftScope) where State: RawRepresentable, State.RawValue == String {
        self.client = client
        self.scope = scope
        encodeState = { Data($0.rawValue.utf8) }
        decodeState = { data in
            guard let value = State(rawValue: String(decoding: data, as: UTF8.self)) else {
                throw WatchIssue.changed
            }
            return value
        }
    }

    package init(bytes client: ChecklistClient, scope: DraftScope) where State == Data {
        self.client = client
        self.scope = scope
        encodeState = { $0 }
        decodeState = { $0 }
    }

    package func readDraft(in installation: InstallationScope) async throws -> Data? {
        try await client.draftSnapshot(scope, in: installation).data
    }

    package func readDraft() async throws -> Data? {
        try await client.draft(for: scope)
    }

    package func storeDraft(_ data: Data?, in installation: InstallationScope) async throws {
        try await client.storeDraft(data, at: scope, in: installation)
    }

    package func replaceDraft(_ data: Data?, matching previous: Data?, in installation: InstallationScope) async throws {
        guard try await client.replaceAdminDraft(scope, in: installation, with: data, where: { $0 == previous }) else {
            throw ClientError.stale
        }
    }

    package func replaceDraft(_ data: Data?, matchingDigest digest: String?,
                              in installation: InstallationScope) async throws -> Bool {
        try await client.replaceAdminDraft(scope, in: installation, with: data, where: { $0?.ownerDigest == digest })
    }

    package func replaceDraft(_ data: Data?, in installation: InstallationScope,
                              where matches: @Sendable @escaping (Data?) -> Bool) async throws -> Bool {
        try await client.replaceAdminDraft(scope, in: installation, with: data, where: matches)
    }

    package func feature(_ state: State) throws -> CommandFeature {
        CommandFeature(scope: scope, content: try encodeState(state))
    }

    package func hasPending() async throws -> Bool {
        try await client.featureCommand(for: scope) != nil
    }

    package func rawPending() async throws -> (id: String, arguments: Data, content: Data?)? {
        guard let saved = try await client.featureCommand(for: scope) else { return nil }
        return (saved.id, saved.arguments, saved.content)
    }

    package func ownsPending(id: String, matching expectedContent: Data?) async throws -> Bool {
        guard let saved = try await client.featureCommand(for: scope) else { return false }
        return saved.id.opaqueID == id.opaqueID && saved.content == expectedContent
    }

    package func pending() async throws -> AdminPendingCommand<State>? {
        guard let saved = try await client.featureCommand(for: scope) else { return nil }
        guard let content = saved.content else { throw WatchIssue.changed }
        return AdminPendingCommand(id: saved.id, arguments: saved.arguments, state: try decodeState(content))
    }

    package func pendingDetails(id: String) async throws -> (command: AdminPendingCommand<State>, method: String) {
        guard let saved = try await client.featureCommand(for: scope),
              saved.id.opaqueID == id.opaqueID,
              let content = saved.content,
              let entry = try await client.pendingFeature(for: id),
              entry.scope == scope,
              entry.arguments == saved.arguments else { throw ClientError.stale }
        let command = AdminPendingCommand(id: saved.id, arguments: saved.arguments, state: try decodeState(content))
        return (command, entry.method)
    }

    package func recover(_ id: String, retiringAbsence: Bool = true,
                         swallowingTransient: Bool = false) async throws -> AdminJournalRecovery {
        let receipt: CommandReceipt?
        do {
            receipt = try await client.recoverCommand(id, retiringAbsence: retiringAbsence)
        } catch {
            if swallowingTransient, Self.isTransient(error) { return .pending(id) }
            throw error
        }
        guard let receipt else {
            if retiringAbsence, try await client.featureCommand(for: scope) != nil { return .pending(id) }
            return .absent
        }
        switch try await OwnerResult.observe(receipt, feature: scope, using: client) {
        case .pending(let pendingID): return .pending(pendingID)
        case .committed(let committedID, let data): return .committed(committedID, data)
        }
    }

    package func recoverReceipt(_ id: String, retiringAbsence: Bool) async throws -> CommandReceipt? {
        guard let receipt = try await client.recoverCommand(id, retiringAbsence: retiringAbsence) else {
            if retiringAbsence, try await client.featureCommand(for: scope) != nil { throw ClientError.stale }
            return nil
        }
        return receipt
    }

    package func retire(_ id: String) async throws {
        try await client.retireFeature(scope, commandID: id)
    }

    package func retire(_ id: String, matching expectedContent: Data?, in installation: InstallationScope,
                        clearingDraft draftScope: DraftScope? = nil,
                        whenDraftMatches: (@Sendable (Data) -> Bool)? = nil) async throws {
        try await client.retireAdminCommand(
            id, feature: CommandFeature(scope: scope, content: expectedContent), in: installation,
            clearingDraft: draftScope, whenDraftMatches: whenDraftMatches
        )
    }

    private static func isTransient(_ error: any Error) -> Bool {
        switch error {
        case ClientError.outcomeUnknown, ClientError.invalidResponse, ClientError.offline: true
        default: false
        }
    }
}

private struct DraftConditionMismatch: Error {}

package extension ChecklistClient {
    /// Atomically replaces a scoped draft in one actor turn only when `matches(existing)` holds.
    func replaceAdminDraft(
        _ target: DraftScope,
        in installation: InstallationScope,
        with data: Data?,
        where matches: @Sendable (Data?) -> Bool
    ) throws -> Bool {
        guard try currentScope() == installation else { throw ClientError.stale }
        do {
            try updateDraft(target) { existing in
                guard matches(existing) else { throw DraftConditionMismatch() }
                return data
            }
            return true
        } catch is DraftConditionMismatch {
            return false
        }
    }

    /// Atomically verifies and retires a feature command and optionally clears its matching draft in one actor turn.
    func retireAdminCommand(
        _ id: String,
        feature: CommandFeature,
        in installation: InstallationScope,
        clearingDraft draftTarget: DraftScope? = nil,
        whenDraftMatches: (@Sendable (Data) -> Bool)? = nil
    ) throws {
        guard try currentScope() == installation,
              let current = try featureCommand(for: feature.scope),
              current.id.opaqueID == id.opaqueID,
              current.content == feature.content else { throw ClientError.stale }
        try retireFeature(feature.scope, commandID: id)
        if let draftTarget, let whenDraftMatches,
           let data = try draft(for: draftTarget), whenDraftMatches(data) {
            try storeDraft(nil, at: draftTarget, in: installation)
        }
    }
}
