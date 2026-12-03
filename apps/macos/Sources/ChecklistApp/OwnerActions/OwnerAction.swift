import CryptoKit
import ChecklistTransport
import Foundation

struct OwnerAction: Sendable {
    let intent: OwnerIntent
    let verify: @Sendable () async throws -> Void

    init(
        _ method: String, project: String?, subject: String, fields: [String: WatchValue],
        route: [String]? = nil, verify: @escaping @Sendable () async throws -> Void
    ) throws {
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

    func submit(using client: ChecklistClient, scope: InstallationScope, feature: CommandFeature? = nil) async throws -> CommandReceipt {
        try await client.sendOwnerCommand(intent, feature: feature) {
            try await verify()
            guard try await client.currentScope() == scope else { throw ClientError.stale }
        }
    }

    func send(using client: ChecklistClient, scope: InstallationScope, feature: CommandFeature? = nil) async throws -> OwnerResult {
        do {
            let receipt = try await submit(using: client, scope: scope, feature: feature)
            return try await OwnerResult.observe(receipt, feature: feature?.scope, using: client)
        } catch ClientError.outcomeUnknown(let id) {
            return .pending(id)
        }
    }

    func retry(_ id: String, using client: ChecklistClient, scope: InstallationScope,
               feature: DraftScope? = nil) async throws -> OwnerResult {
        guard try await client.currentScope() == scope else { throw ClientError.stale }
        do {
            let receipt = try await client.retryOwnerCommand(id, matching: intent) {
                try await verify()
                guard try await client.currentScope() == scope else { throw ClientError.stale }
            }
            return try await OwnerResult.observe(receipt, feature: feature, using: client)
        } catch ClientError.outcomeUnknown(let id) {
            return .pending(id)
        }
    }
}

enum OwnerResult: Equatable, Sendable {
    case pending(String)
    case committed(String, WatchValue)

    static func == (lhs: Self, rhs: Self) -> Bool {
        switch (lhs, rhs) {
        case (.pending(let a), .pending(let b)): a.opaqueID == b.opaqueID
        case (.committed(let a, let left), .committed(let b, let right)): a.opaqueID == b.opaqueID && left == right
        default: false
        }
    }

    var id: String {
        switch self {
        case .pending(let id), .committed(let id, _): id
        }
    }

    init(_ receipt: CommandReceipt) throws {
        try self.init(id: receipt.id, body: receipt.body)
    }

    init(id: String, body: Data) throws {
        let response = try JSONDecoder().decode(WatchValue.self, from: body)
        guard response["command_id"].string.opaqueID == id.opaqueID else { throw ClientError.invalidResponse }
        switch response["command_outcome"].string {
        case "succeeded", "committed":
            guard case .object = response["data"] else { throw ClientError.invalidResponse }
            self = .committed(id, response["data"])
        case "accepted", "unknown":
            self = .pending(id)
        case "failed", "rejected":
            let code = response["error"]["code"].string
            let status: Int = switch code {
            case "REVISION_CONFLICT", "REQUEST_CHANGED", "TARGET_CHANGED", "MEDIA_BASIS_CHANGED": 412
            case "FORBIDDEN", "HUMAN_CHANNEL_REQUIRED", "SCOPE_DENIED", "INVALID_OWNER_PROOF": 403
            default: 409
            }
            throw ClientError.refused(status: status, code: code)
        default:
            throw ClientError.invalidResponse
        }
    }

    static func observe(_ receipt: CommandReceipt, feature: DraftScope?, using client: ChecklistClient) async throws -> Self {
        do { return try Self(receipt) }
        catch {
            if let feature, ["failed", "rejected"].contains(receipt.outcome) {
                try await client.retireFeature(feature, commandID: receipt.id)
            }
            throw error
        }
    }

    static func recoverFeature(_ id: String, target: DraftScope, using client: ChecklistClient) async throws -> Self {
        guard let receipt = try await client.recoverCommand(id) else { return .pending(id) }
        return try await observe(receipt, feature: target, using: client)
    }

    // ConnectionModel can already have looked up a terminal result and drained the
    // transport journal. The retained receipt is still readable by this exact issuer.
    static func recover(
        _ id: String, project: String?, using client: ChecklistClient, scope: InstallationScope
    ) async throws -> Self {
        guard UUID(uuidString: id) != nil, try await client.currentScope() == scope else {
            throw ClientError.stale
        }
        do {
            guard let receipt = try await client.recoverCommand(id) else { return .pending(id) }
            return try Self(receipt)
        } catch ClientError.invalidRequest {
            guard try await !client.pendingCommandIDs().contains(where: { $0.opaqueID == id.opaqueID }) else {
                throw ClientError.invalidRequest
            }
        }
        let projection = try await client.read(
            .init(["v1", "commands", id], projectID: project, reusable: false)
        )
        guard try await client.currentScope() == scope else { throw ClientError.stale }
        return try Self(id: id, body: projection.body)
    }
}

extension ChecklistClient {
    func ownerMediaRead(_ operation: MediaRead, project: String, fields: [String: WatchValue]) async throws -> WatchValue {
        var body = fields
        body["project_id"] = .string(project)
        return try await readMedia(operation, project: project, body: JSONEncoder().encode(body)).decode(WatchValue.self)
    }

    func ownerRead(
        _ path: [String], project: String? = nil, arguments: [URLQueryItem] = []
    ) async throws -> WatchValue {
        try await read(.init(path, arguments: arguments, projectID: project, reusable: false))
            .decode(WatchValue.self)
    }

    func ownerQuery(_ method: String, project: String, fields: [String: String]) async throws -> WatchValue {
        let args = fields.merging(["project_id": project]) { _, project in project }
        return try await ownerRead(["v1", "queries", method], project: project,
                                   arguments: args.sorted(by: { $0.key < $1.key }).map(URLQueryItem.init))
    }
}

extension WatchValue {
    func ownerFields(_ keys: [String]) -> [String: WatchValue] {
        fields.filter { keys.contains($0.key) }
    }

    func requiredText(_ key: String) throws -> String {
        guard let text = self[key].string, !text.isEmpty else { throw ClientError.invalidResponse }
        return text
    }

    func requiredRevision(_ key: String = "revision") throws -> Int64 {
        guard let value = self[key].integer, value > 0 else { throw ClientError.invalidResponse }
        return value
    }

    func requireArray(_ key: String) throws -> [WatchValue] {
        guard case .array(let rows) = self[key] else { throw ClientError.invalidResponse }
        return rows
    }
}

extension Data {
    var ownerDigest: String { SHA256.hash(data: self).map { String(format: "%02x", $0) }.joined() }
}
