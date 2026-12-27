import ChecklistOwner
import ChecklistTransport
import Foundation

package struct ProjectSettingsClient: Sendable {
    package let client: ChecklistClient
    package let scope: InstallationScope
    let isCurrent: @Sendable () async -> Bool
    private let namespace: String
    package var feature: CommandFeature?

    package init(client: ChecklistClient, scope: InstallationScope, namespace: UUID = UUID(),
         isCurrent: @escaping @Sendable () async -> Bool) {
        self.client = client
        self.scope = scope
        self.namespace = namespace.uuidString
        self.isCurrent = isCurrent
    }

    package func authorize() async throws {
        try Task.checkCancellation()
        guard await isCurrent(), try await client.currentScope() == scope else { throw ClientError.stale }
    }

    package func project(_ id: String) async throws -> WatchValue {
        let catalog = try await client.ownerRead(["v1", "projects"], arguments: [
            .init(name: "include_archived", value: "true")
        ], namespace: namespace)
        guard let row = try catalog.requireArray("projects").first(where: {
            $0["id"].string.opaqueID == id.opaqueID
        }) else { throw ClientError.revoked }
        try await authorize()
        return row
    }

    package func read(_ section: String, project: String, arguments: [URLQueryItem] = []) async throws -> WatchValue {
        let data = try await client.ownerRead(["v1", "projects", project, section], project: project, arguments: arguments, namespace: namespace)
        try await authorize()
        return data
    }

    package func verify(_ basis: ProjectRevision) async throws {
        let current = try await project(basis.project)
        guard current["id"].string.opaqueID == basis.project.opaqueID,
              current["revision"].integer == basis.revision else { throw ClientError.stale }
    }

    package func send(_ command: ProjectCommand) async throws -> OwnerResult {
        let action = try OwnerAction(command.method, project: command.project, subject: command.subject,
                                     fields: command.fields, route: command.route) {
            try await authorize()
            if let basis = command.basis { try await verify(basis) }
            try await command.verifyExtra()
            try await authorize()
        }
        let result = try await action.send(using: client, scope: scope, feature: feature)
        if let feature, case .committed(let id, _) = result,
           ["upload_reserve", "upload_commit"].contains(command.method) {
            try await client.retireFeature(feature.scope, commandID: id)
        }
        return result
    }

    func recover(_ id: String, project: String?) async throws -> OwnerResult {
        try await authorize()
        let result = try await recoverReceipt(id, project: project)
        try await authorize()
        return result
    }

    private func recoverReceipt(_ id: String, project: String?) async throws -> OwnerResult {
        let receipt: CommandReceipt?
        do {
            receipt = try await client.recoverCommand(id)
            guard let receipt else { return .pending(id) }
            return try Self.result(id, body: receipt.body)
        } catch ClientError.invalidRequest {
            guard try await !client.pendingCommandIDs().contains(where: { $0.opaqueID == id.opaqueID })
            else { throw ClientError.invalidRequest }
        }
        let reply = try await client.read(.init(["v1", "commands", id], projectID: project, scopeGeneration: namespace, reusable: false))
        return try Self.result(id, body: reply.body)
    }

    private static func result(_ id: String, body: Data) throws -> OwnerResult {
        let reply = try JSONDecoder().decode(WatchValue.self, from: body)
        guard reply["command_id"].string.opaqueID == id.opaqueID else { throw ClientError.invalidResponse }
        switch reply["command_outcome"].string {
        case "succeeded", "committed":
            guard case .object = reply["data"] else { throw ClientError.invalidResponse }
            return .committed(id, reply["data"])
        case "accepted", "unknown": return .pending(id)
        case "failed", "rejected": throw ProjectReceiptFailure(code: reply["error"]["code"].string)
        default: throw ClientError.invalidResponse
        }
    }
}

package struct ProjectRevision: Sendable {
    package let project: String
    package let revision: Int64
    package init(_ row: WatchValue, project: String) throws {
        guard !project.isEmpty, row["id"].string.opaqueID == project.opaqueID else {
            throw ClientError.invalidResponse
        }
        self.project = project
        self.revision = try row.requiredRevision()
    }

    var fields: [String: WatchValue] { ["expected_revision": .integer(revision)] }
}

package struct ProjectCommand: Sendable {
    package let method: String
    let project: String?
    let subject: String
    package let fields: [String: WatchValue]
    package var basis: ProjectRevision?
    var route: [String]?
    package var verifyExtra: @Sendable () async throws -> Void = {}

    package static func edit(_ basis: ProjectRevision, _ fields: [String: WatchValue]) -> Self {
        bound("project_edit", basis, fields)
    }

    package static func archive(_ basis: ProjectRevision, archived: Bool) -> Self {
        bound("project_archive", basis, ["archived": .boolean(archived)])
    }

    package static func changeAgentRule(_ basis: ProjectRevision, allow: Bool) -> Self {
        .bound("project_settings_save", basis, [
            "policy": .object(["agent_rule_changes": .string(allow ? "allowed" : "owner_only")])
        ])
    }

    package static func clearImage(_ basis: ProjectRevision) -> Self {
        .bound("project_icon_clear", basis)
    }

    package static func create(_ kind: ProjectTaxonomyKind, basis: ProjectRevision, fields: [String: WatchValue]) -> Self {
        Self(method: kind.rawValue + "_create", project: basis.project, subject: basis.project, fields: fields, basis: basis)
    }

    static func bound(_ method: String, _ basis: ProjectRevision, _ fields: [String: WatchValue] = [:]) -> Self {
        Self(method: method, project: basis.project, subject: basis.project,
             fields: fields.merging(basis.fields) { _, revision in revision }, basis: basis)
    }
}

struct ProjectReceiptFailure: Error {
    let code: String?
}
