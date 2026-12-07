import CryptoKit
import Foundation

public enum OwnerResult: Equatable, Sendable {
    case pending(String)
    case committed(String, WatchValue)

    public static func == (lhs: Self, rhs: Self) -> Bool {
        switch (lhs, rhs) {
        case (.pending(let a), .pending(let b)): a.opaqueID == b.opaqueID
        case (.committed(let a, let left), .committed(let b, let right)): a.opaqueID == b.opaqueID && left == right
        default: false
        }
    }

    package var isPending: Bool {
        if case .pending = self { return true }
        return false
    }

    public var id: String {
        switch self {
        case .pending(let id), .committed(let id, _): id
        }
    }

    package init(_ receipt: CommandReceipt) throws {
        try self.init(id: receipt.id, body: receipt.body)
    }

    package init(id: String, body: Data) throws {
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

    package static func observe(_ receipt: CommandReceipt, feature: DraftScope?, using client: ChecklistClient) async throws -> Self {
        do { return try Self(receipt) }
        catch {
            if let feature, ["failed", "rejected"].contains(receipt.outcome) {
                try await client.retireFeature(feature, commandID: receipt.id)
            }
            throw error
        }
    }

    public static func recoverFeature(_ id: String, target: DraftScope, using client: ChecklistClient) async throws -> Self {
        guard let receipt = try await client.recoverCommand(id) else { return .pending(id) }
        return try await observe(receipt, feature: target, using: client)
    }

    // ConnectionModel can already have looked up a terminal result and drained the
    // transport journal. The retained receipt is still readable by this exact issuer.
    public static func recover(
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

package enum OwnerReadNamespace {
    @TaskLocal package static var current: String?
}

extension ChecklistClient {
    package func ownerMediaRead(_ operation: MediaRead, project: String, fields: [String: WatchValue]) async throws -> WatchValue {
        var body = fields
        body["project_id"] = .string(project)
        return try await readMedia(operation, project: project, body: JSONEncoder().encode(body)).decode(WatchValue.self)
    }

    public func ownerRead(
        _ path: [String], project: String? = nil, arguments: [URLQueryItem] = [], namespace: String? = nil
    ) async throws -> WatchValue {
        try await read(.init(path, arguments: arguments, projectID: project, scopeGeneration: namespace ?? OwnerReadNamespace.current, reusable: false))
            .decode(WatchValue.self)
    }

    package func ownerQuery(_ method: String, project: String, fields: [String: String]) async throws -> WatchValue {
        let args = fields.merging(["project_id": project]) { _, project in project }
        return try await ownerRead(["v1", "queries", method], project: project,
                                   arguments: args.sorted(by: { $0.key < $1.key }).map(URLQueryItem.init))
    }
}

extension WatchValue {
    package func ownerFields(_ keys: [String]) -> [String: WatchValue] {
        fields.filter { keys.contains($0.key) }
    }

    public func requiredText(_ key: String) throws -> String {
        guard let text = self[key].string, !text.isEmpty else { throw ClientError.invalidResponse }
        return text
    }

    public func requiredRevision(_ key: String = "revision") throws -> Int64 {
        guard let value = self[key].integer, value > 0 else { throw ClientError.invalidResponse }
        return value
    }

    public func requireArray(_ key: String) throws -> [WatchValue] {
        guard case .array(let rows) = self[key] else { throw ClientError.invalidResponse }
        return rows
    }
}

extension Data {
    public var ownerDigest: String { SHA256.hash(data: self).map { String(format: "%02x", $0) }.joined() }
}
