import ChecklistTransport
import Foundation

public struct OwnerAction: Sendable {
    package let intent: OwnerIntent
    let verify: @Sendable () async throws -> Void

    public init(
        _ method: String, project: String?, subject: String, fields: [String: WatchValue],
        verify: @escaping @Sendable () async throws -> Void
    ) throws {
        try self.init(method, target: (project, subject), fields: fields, route: nil, verify: verify)
    }

    public init(
        _ method: String, target: (project: String?, subject: String), fields: [String: WatchValue],
        route: [String]?, verify: @escaping @Sendable () async throws -> Void
    ) throws {
        let (project, subject) = target
        var arguments = fields
        arguments["project_id"] = project.map(WatchValue.string)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        intent = try OwnerIntent(
            method: method, target: .init(projectID: project, form: method + ":" + subject),
            arguments: encoder.encode(arguments), route: route, bodyFields: .init(projectID: project != nil)
        )
        self.verify = verify
    }

    package func submit(using client: ChecklistClient, scope: InstallationScope, feature: CommandFeature? = nil) async throws -> CommandReceipt {
        try await client.sendOwnerCommand(intent, feature: feature) {
            try await verify()
            guard try await client.currentScope() == scope else { throw ClientError.stale }
        }
    }

    public func send(using client: ChecklistClient, scope: InstallationScope, feature: CommandFeature? = nil) async throws -> OwnerResult {
        do {
            let receipt = try await submit(using: client, scope: scope, feature: feature)
            let result = try await OwnerResult.observe(receipt, feature: feature?.scope, using: client)
            if result.isPending { await MainActor.run { MediaDecisionIssue.notifyPendingChanged(client, added: true) } }
            return result
        } catch ClientError.outcomeUnknown(let id) {
            await MainActor.run { MediaDecisionIssue.notifyPendingChanged(client, added: true) }
            return .pending(id)
        }
    }

    public func retry(_ id: String, using client: ChecklistClient, scope: InstallationScope,
                      feature: DraftScope? = nil) async throws -> OwnerResult {
        do {
            let receipt = try await resubmit(id, using: client, scope: scope)
            return try await OwnerResult.observe(receipt, feature: feature, using: client)
        } catch ClientError.outcomeUnknown(let id) {
            return .pending(id)
        }
    }

    /// Check or retry the exact saved command and return its raw receipt, so a caller can read a rejection's details.
    package func resubmit(_ id: String, using client: ChecklistClient, scope: InstallationScope) async throws -> CommandReceipt {
        guard try await client.currentScope() == scope else { throw ClientError.stale }
        return try await client.retryOwnerCommand(id, matching: intent) {
            try await verify()
            guard try await client.currentScope() == scope else { throw ClientError.stale }
        }
    }
}
