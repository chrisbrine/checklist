import Foundation

package struct MachineApprovalIntent: Sendable {
    package enum Policy: Equatable, Sendable { case cli, mac, container }
    package let approval: OwnerIntent
    package let installation: OwnerInstallation
    package let digest: String

    package init(_ bytes: Data, digest: String, epoch: String, policy: Policy = .cli) throws {
        let envelope = try Self.envelope(bytes, digest: digest, epoch: epoch)
        let body = try Self.object(envelope.body, keys: ["purpose", "target", "machine"])
        try Self.validateGrant(body, policy: policy)
        installation = envelope.installation
        self.digest = digest
        approval = OwnerIntent(method: "POST /v1/auth/machines/enrollments",
                               target: .init(projectID: nil, form: "machine-approval-\(digest)"),
                               arguments: try JSONSerialization.data(withJSONObject: body),
                               route: ["v1", "auth", "machines", "enrollments"])
    }

    package static func envelope(_ bytes: Data, digest: String, epoch: String)
        throws -> (installation: OwnerInstallation, body: [String: Any]) {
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
        guard let body = input["body"] as? [String: Any] else { throw ClientError.invalidRequest }
        return (.init(origin: origin, serverID: server, incarnation: incarnation, authorityEpoch: epoch), body)
    }

    private static func validateGrant(_ body: [String: Any], policy: Policy) throws {
        let key = try object(body["target"], keys: ["issuer_id", "fingerprint", "purpose"])
        guard let machine = body["machine"] as? [String: Any] else { throw ClientError.invalidRequest }
        guard Set(machine.keys).subtracting(["host"]) == ["providers", "workspaces"] else { throw ClientError.invalidRequest }
        if let host = machine["host"] { try validateHost(host, policy: policy) }
        guard body["purpose"] as? String == "machine_enroll", key["purpose"] as? String == "machine_attestation",
              let fingerprint = key["fingerprint"] as? String, fingerprint.isDigest, identifier(key["issuer_id"]),
              let providers = machine["providers"] as? [String],
              let workspaces = machine["workspaces"] as? [[String: Any]], !workspaces.isEmpty else { throw ClientError.invalidRequest }
        let scopes = try workspaces.map { try validateWorkspace($0, policy: policy) }
        if policy == .mac { try validateMacGrants(workspaces, providers: providers, scopes: scopes) }
        else { try validateAgentGrant(workspaces, providers: providers, scopes: scopes, policy: policy) }
    }

    private static func validateAgentGrant(_ workspaces: [[String: Any]], providers: [String], scopes: [String], policy: Policy) throws {
        let (suffix, limit) = policy == .container ? ("container", 32) : ("cli", 1)
        let allowed = policy == .container ? ["claude", "codex", "gemini"] : ["claude", "codex"]
        guard providers.count == 1, let provider = providers.first, allowed.contains(provider), scopes.count <= limit,
              distinct(workspaces), scopes.allSatisfy({ $0 == "\(provider)_\(suffix)" }) else { throw ClientError.invalidRequest }
    }

    private static func distinct(_ workspaces: [[String: Any]]) -> Bool {
        ["id", "root_ref"].allSatisfy { key in Set(workspaces.compactMap { $0[key] as? String }).count == workspaces.count }
    }

    private static func validateHost(_ value: Any, policy: Policy) throws {
        let data = try JSONSerialization.data(withJSONObject: value, options: [.fragmentsAllowed])
        let host = try MachineHost(wire: JSONDecoder().decode(WatchValue.self, from: data))
        guard policy != .mac || host.platform == "macos" else { throw ClientError.invalidRequest }
    }

    private static func validateWorkspace(_ workspace: [String: Any], policy: Policy) throws -> String {
        guard Set(workspace.keys) == ["id", "project_id", "root_ref", "root_fingerprint", "binding_scope", "permission", "capabilities"],
              identifier(workspace["project_id"]), identifier(workspace["id"]), identifier(workspace["root_ref"]),
              let fingerprint = workspace["root_fingerprint"] as? String, fingerprint.isDigest,
              let scope = workspace["binding_scope"] as? String,
              let permission = workspace["permission"] as? String, ["read", "write"].contains(permission),
              let capabilities = workspace["capabilities"] as? [String], AgentCapabilities.accepts(capabilities),
              capabilities.sorted() == capabilities else { throw ClientError.invalidRequest }
        guard policy != .mac || (permission == "write" && capabilities == AgentCapabilities.full) else { throw ClientError.invalidRequest }
        return scope
    }

    private static func validateMacGrants(_ workspaces: [[String: Any]], providers: [String], scopes: [String]) throws {
        let allowed = ["claude_desktop": "claude", "codex_desktop": "codex", "codex_cli": "codex",
                       "claude_mac": "claude", "codex_mac": "codex", "gemini_mac": "gemini"]
        let matched = scopes.compactMap { allowed[$0] }
        let projects = Set(workspaces.compactMap { $0["project_id"] as? String })
        guard workspaces.count <= 32, matched.count == scopes.count, scopes.contains(where: { $0.hasSuffix("_desktop") }),
              projects.count == 1, projects.first.map(MachineHost.validComputer) == true, distinct(workspaces),
              Set(matched).sorted() == providers else { throw ClientError.invalidRequest }
    }

    private static func object(_ value: Any?, keys: Set<String>) throws -> [String: Any] {
        guard let object = value as? [String: Any], Set(object.keys) == keys else { throw ClientError.invalidRequest }
        return object
    }

    static func identifier(_ value: Any?) -> Bool {
        (value as? String)?.isMachineIdentifier == true
    }
}
