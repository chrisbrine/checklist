import ChecklistOwner
import ChecklistTransport
import Foundation

struct ProjectSettingsClient: Sendable {
    let client: ChecklistClient
    let scope: InstallationScope
    let isCurrent: @Sendable () async -> Bool
    private let namespace: String

    init(client: ChecklistClient, scope: InstallationScope, namespace: UUID = UUID(),
         isCurrent: @escaping @Sendable () async -> Bool) {
        self.client = client
        self.scope = scope
        self.namespace = namespace.uuidString
        self.isCurrent = isCurrent
    }

    func authorize() async throws {
        try Task.checkCancellation()
        guard await isCurrent(), try await client.currentScope() == scope else { throw ClientError.stale }
    }

    func project(_ id: String) async throws -> WatchValue {
        let catalog = try await client.ownerRead(["v1", "projects"], arguments: [
            .init(name: "include_archived", value: "true")
        ], namespace: namespace)
        guard let row = try catalog.requireArray("projects").first(where: {
            $0["id"].string.opaqueID == id.opaqueID
        }) else { throw ClientError.revoked }
        try await authorize()
        return row
    }

    func read(_ section: String, project: String, arguments: [URLQueryItem] = []) async throws -> WatchValue {
        let data = try await client.ownerRead(["v1", "projects", project, section], project: project, arguments: arguments, namespace: namespace)
        try await authorize()
        return data
    }

    func verify(_ basis: ProjectRevision) async throws {
        let current = try await project(basis.project)
        guard current["id"].string.opaqueID == basis.project.opaqueID,
              current["revision"].integer == basis.revision else { throw ClientError.stale }
    }

    func send(_ command: ProjectCommand) async throws -> OwnerResult {
        let action = try OwnerAction(command.method, project: command.project, subject: command.subject,
                                     fields: command.fields, route: command.route) {
            try await authorize()
            if let basis = command.basis { try await verify(basis) }
            try await command.verifyExtra()
            try await authorize()
        }
        return try await action.send(using: client, scope: scope)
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

struct ProjectRevision: Sendable {
    let project: String
    let revision: Int64
    init(_ row: WatchValue, project: String) throws {
        guard !project.isEmpty, row["id"].string.opaqueID == project.opaqueID else {
            throw ClientError.invalidResponse
        }
        self.project = project
        self.revision = try row.requiredRevision()
    }

    var fields: [String: WatchValue] { ["expected_revision": .integer(revision)] }
}

struct ProjectCommand: Sendable {
    let method: String
    let project: String?
    let subject: String
    let fields: [String: WatchValue]
    var basis: ProjectRevision?
    var route: [String]?
    var verifyExtra: @Sendable () async throws -> Void = {}

    static func edit(_ basis: ProjectRevision, _ fields: [String: WatchValue]) -> Self {
        bound("project_edit", basis, fields)
    }

    static func archive(_ basis: ProjectRevision, archived: Bool) -> Self {
        bound("project_archive", basis, ["archived": .boolean(archived)])
    }

    static func bound(_ method: String, _ basis: ProjectRevision, _ fields: [String: WatchValue] = [:]) -> Self {
        Self(method: method, project: basis.project, subject: basis.project,
             fields: fields.merging(basis.fields) { _, revision in revision }, basis: basis)
    }
}

struct ProjectReceiptFailure: Error {
    let code: String?
}
