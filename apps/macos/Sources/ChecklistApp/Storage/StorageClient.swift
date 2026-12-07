import ChecklistOwner
import ChecklistTransport
import CryptoKit
import Foundation

public struct StorageClient: Sendable {
    let client: ChecklistClient
    private let namespace: String

    public init(_ client: ChecklistClient, namespace: UUID = UUID()) {
        self.client = client
        self.namespace = namespace.uuidString
    }

    func read(_ method: String, project: String? = nil, fields: [String: String] = [:]) async throws -> WatchValue {
        var query = fields
        query["project_id"] = project
        return try await read(["v1", "queries", method], project: project, fields: query)
    }

    func read(_ path: [String], project: String? = nil, fields: [String: String] = [:]) async throws -> WatchValue {
        let arguments = fields.sorted { $0.key < $1.key }.map { URLQueryItem(name: $0.key, value: $0.value) }
        return try await client.read(.init(path, arguments: arguments, projectID: project, scopeGeneration: namespace, reusable: false))
            .decode(WatchValue.self)
    }

    func confirm(_ target: StorageIntent) async throws -> CommandReceipt {
        let feature = try target.feature()
        if let saved = try await client.featureCommand(for: target.intent.target) {
            guard saved.content == feature.content else { throw PriorStorageCommand(id: saved.id) }
            if let receipt = try await client.recoverCommand(saved.id) {
                return receipt
            } else {
                return try await client.retryOwnerCommand(saved.id, matching: target.intent, verifyTarget: {
                    try await target.verify(using: self)
                })
            }
        }
        return try await client.sendOwnerCommand(target.intent, feature: feature) {
            try await target.verify(using: self)
        }
    }

    func verifyBackupReceipt(_ receipt: StorageResult) async throws {
        guard let id = receipt.operation, receipt.data["backup_id"].string == id,
              let digest = receipt.data["manifest_sha256"].string, digest.isBackupDigest else {
            throw ClientError.invalidResponse
        }
        let verified = try await read(["v1", "backups", id])
        guard verified["backup_id"].string == id, verified["status"].string == "complete",
              verified["manifest_sha256"].string == digest,
              let instant = verified["verified_at"].string, !instant.isEmpty else { throw ClientError.integrity }
    }
}

struct PriorStorageCommand: Error {
    let id: String
}

struct StorageIntent: Sendable {
    let intent: OwnerIntent
    let check: Check?

    struct Check: Sendable {
        var path: [String]
        var query: [String: String] = [:]
        var field: [String]
        var value: WatchValue
    }

    init(_ method: String, project: String? = nil, key: String? = nil,
         fields: [String: WatchValue] = [:], check: Check? = nil) throws {
        var args = fields
        args["project_id"] = project.map(WatchValue.string)
        intent = OwnerIntent(method: method, target: .init(projectID: project, form: key.map { method + ":" + $0 } ?? method),
                            arguments: try Self.encode(args), bodyFields: .init(projectID: project != nil))
        self.check = check
    }

    init(backup: String, project: String, fields: [String: WatchValue]) throws {
        var args = fields
        args["backup_id"] = .string(backup)
        args["project_id"] = .string(project)
        intent = OwnerIntent(method: "backup_export", target: .init(projectID: project, form: "backup_export:" + backup),
                             arguments: try Self.encode(args), route: ["v1", "backups", backup, "export"],
                             pathArgumentNames: ["backup_id"], bodyFields: .init(projectID: true))
        check = nil
    }

    func feature() throws -> CommandFeature {
        CommandFeature(scope: intent.target, content: Data(SHA256.hash(data: try Self.encode(intent))))
    }

    private static func encode(_ value: some Encodable) throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        return try encoder.encode(value)
    }

    func verify(using client: StorageClient) async throws {
        guard let check else { return }
        let snapshot = try await client.read(check.path, project: intent.target.projectID, fields: check.query)
        guard check.field.reduce(snapshot, { $0[$1] }) == check.value else { throw ClientError.stale }
    }
}

struct StorageResult: Equatable {
    let command: String
    let operation: String?
    let outcome: String
    let data: WatchValue
    let error: String?

    var succeeded: Bool { ["succeeded", "committed"].contains(outcome) }
    var pending: Bool { ["accepted", "unknown"].contains(outcome) }

    var statusText: String {
        switch outcome {
        case "accepted": data["state"].string == "running" ? "Running" : "Queued"
        case "succeeded", "committed": "Completed"
        case "unknown": "The outcome is unknown."
        default: error.map { "Refused or failed (\($0))." } ?? "Refused or failed."
        }
    }

    init(_ receipt: CommandReceipt) {
        let envelope = (try? JSONDecoder().decode(WatchValue.self, from: receipt.body)) ?? .null
        command = receipt.id
        operation = receipt.operationID
        outcome = receipt.outcome
        data = envelope["data"]
        error = envelope["error"]["code"].string
    }
}
