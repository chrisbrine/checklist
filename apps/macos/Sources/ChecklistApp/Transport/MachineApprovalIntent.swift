import Foundation

struct MachineApprovalIntent: Sendable {
    let approval: OwnerIntent
    let installation: OwnerInstallation
    let digest: String

    init(_ bytes: Data, digest: String, epoch: String) throws {
        let canonical = try CanonicalJSON.encode(bytes)
        guard digest.isDigest, canonical.sha256 == digest, epoch.isGeneration else {
            throw ClientError.invalidProof
        }
        let input = try Self.object(JSONSerialization.jsonObject(with: canonical), keys: ["origin", "installation", "body"])
        let target = try Self.object(input["installation"], keys: ["server_id", "incarnation"])
        guard let address = input["origin"] as? String, let origin = try? ServerOrigin(address),
              address == origin.description, let server = target["server_id"] as? String, server.isWireUUID,
              let incarnation = target["incarnation"] as? String, incarnation.isWireUUID else {
            throw ClientError.invalidRequest
        }
        let body = try Self.object(input["body"], keys: ["purpose", "target", "machine"])
        try Self.validateGrant(body)
        installation = .init(origin: origin, serverID: server, incarnation: incarnation, authorityEpoch: epoch)
        self.digest = digest
        approval = OwnerIntent(method: "POST /v1/auth/machines/enrollments",
                               target: .init(projectID: nil, form: "machine-approval-\(digest)"),
                               arguments: try JSONSerialization.data(withJSONObject: body),
                               route: ["v1", "auth", "machines", "enrollments"])
    }

    private static func validateGrant(_ body: [String: Any]) throws {
        let key = try object(body["target"], keys: ["issuer_id", "fingerprint", "purpose"])
        let machine = try object(body["machine"], keys: ["providers", "workspaces"])
        guard body["purpose"] as? String == "machine_enroll", key["purpose"] as? String == "machine_attestation",
              let fingerprint = key["fingerprint"] as? String, fingerprint.isDigest, identifier(key["issuer_id"]),
              let providers = machine["providers"] as? [String], providers.count == 1,
              let provider = providers.first, ["claude", "codex"].contains(provider),
              let workspaces = machine["workspaces"] as? [[String: Any]], workspaces.count == 1,
              let entry = workspaces.first else { throw ClientError.invalidRequest }
        let workspace = try object(entry, keys: ["id", "project_id", "root_ref", "root_fingerprint", "binding_scope",
                                                "permission", "capabilities"])
        try validateWorkspace(workspace, provider: provider)
    }

    private static func validateWorkspace(_ workspace: [String: Any], provider: String) throws {
        guard identifier(workspace["project_id"]),
              identifier(workspace["id"]), identifier(workspace["root_ref"]),
              let fingerprint = workspace["root_fingerprint"] as? String, fingerprint.isDigest,
              workspace["binding_scope"] as? String == "\(provider)_cli",
              let permission = workspace["permission"] as? String, ["read", "write"].contains(permission),
              let capabilities = workspace["capabilities"] as? [String], !capabilities.isEmpty,
              capabilities.count <= 64, capabilities.allSatisfy(identifier),
              Array(Set(capabilities)).sorted() == capabilities else { throw ClientError.invalidRequest }
    }

    private static func object(_ value: Any?, keys: Set<String>) throws -> [String: Any] {
        guard let object = value as? [String: Any], Set(object.keys) == keys else { throw ClientError.invalidRequest }
        return object
    }

    private static func identifier(_ value: Any?) -> Bool {
        guard let string = value as? String, (1...512).contains(string.utf8.count) else { return false }
        return string.utf8.allSatisfy {
            (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || [45, 46, 95].contains($0)
        }
    }
}
