import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

@MainActor @Observable
final class MediaCommandState {
    private(set) var running = false
    private(set) var issue: String?
    private(set) var unavailable = false
    private(set) var receipt: OwnerResult?

    @ObservationIgnored private var action: OwnerAction?
    @ObservationIgnored private var scope: InstallationScope?

    var hasPending: Bool { if case .pending = receipt { true } else { false } }

    /// Why no other command can start now.
    var blocked: String? {
        if running { return "Wait until the command ends." }
        return hasPending ? "Settle the pending result first." : nil
    }

    func send(_ command: MediaCommand, using api: MediaClient) async -> WatchValue? {
        await send(using: api) {
            try command.action(using: api)
        }
    }

    func send(using api: MediaClient, build: () async throws -> OwnerAction) async -> WatchValue? {
        guard !hasPending else { return nil }
        return await perform {
            let scope = try await api.client.currentScope()
            let action = try await build()
            self.scope = scope
            self.action = action
            return try await action.send(using: api.client, scope: scope)
        }
    }

    func recover(using api: MediaClient, retry: Bool) async -> WatchValue? {
        guard case .pending(let id) = receipt, let action, let scope else { return nil }
        let result = await perform {
            if retry { return try await action.retry(id, using: api.client, scope: scope) }
            return try await OwnerResult.recover(id, project: api.project, using: api.client, scope: scope)
        }
        if issue != nil, (try? await api.client.currentScope()) == scope,
           let pending = try? await api.client.pendingCommandIDs(), !pending.contains(where: { $0.opaqueID == id.opaqueID }) {
            receipt = nil
        }
        return result
    }

    private func perform(_ operation: () async throws -> OwnerResult) async -> WatchValue? {
        guard !running else { return nil }
        running = true
        issue = nil
        unavailable = false
        defer { running = false }
        do {
            receipt = try await operation()
            if case .committed(_, let data) = receipt { return data }
        } catch let error as ClientError where error.isUnavailableProjection {
            unavailable = true
            issue = ownerIssue(error)
        } catch {
            issue = ownerIssue(error)
        }
        return nil
    }
}
