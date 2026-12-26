import ChecklistOwner
import ChecklistTransport
import Foundation

struct OwnerApproval: Sendable {
    let entry: InboxEntry
    let record: WatchValue

    static func read(_ client: ChecklistClient, entry: InboxEntry) async throws -> Self {
        try Self(entry: entry, record: await OwnerInboxPage.approval(client, for: entry))
    }

    init(entry: InboxEntry, record: WatchValue) throws {
        let project = entry.id.project.map(WatchValue.string) ?? .null
        guard record["id"].string.opaqueID == entry.id.id.opaqueID, record["project_id"] == project,
              case .object = record["target"], EvidenceTarget.isDigest(record["target"]["fingerprint"].string)
        else { throw WatchIssue.changed }
        self.entry = entry
        self.record = record
    }

    var canUseRequestedCapabilities: Bool {
        record["purpose"].string == "machine_enroll" && record["machine"]["workspaces"].array.contains {
            $0["capabilities"].array.compactMap(\.string) != AgentCapabilities.full
        }
    }

    var canEnrollThisMac: Bool { record["purpose"].string == "machine_enroll" && record["machine"]["host"] == .null }

    func action(client: ChecklistClient, useRequestedCapabilities: Bool = false, localHost: MachineHost? = nil) throws -> OwnerAction {
        let target = record["target"]
        let issuer = try target.requiredText("issuer_id")
        let purpose = try record.requiredText("purpose")
        let path: [String]
        let method: String
        switch (purpose, target["purpose"].string) {
        case ("additional_owner", "owner_signing"):
            guard target["generation"] == .null else { throw ClientError.invalidResponse }
            path = ["v1", "auth", "owner", "enrollments"]
            method = "POST /v1/auth/owner/enrollments"
        case ("machine_enroll", "machine_attestation"):
            guard target["generation"] == .null else { throw ClientError.invalidResponse }
            path = ["v1", "auth", "machines", "enrollments"]
            method = "POST /v1/auth/machines/enrollments"
        case ("owner_key_rotation", "owner_signing"), ("owner_key_rotation", "owner_transport"),
             ("machine_key_rotation", "machine_attestation"):
            guard let generation = target["generation"].string, let n = UInt64(generation),
                  n > 0, String(n) == generation else { throw ClientError.invalidResponse }
            path = ["v1", "auth", "issuers", issuer, "key-approvals"]
            method = "POST /v1/auth/issuers/{id}/key-approvals"
        default: throw ClientError.invalidResponse
        }
        let machine = try approvalMachine(purpose: purpose, useRequestedCapabilities: useRequestedCapabilities, localHost: localHost)
        return try OwnerAction(method, project: nil, subject: entry.id.id, fields: [
            "target": .object(target.ownerFields(["issuer_id", "fingerprint", "purpose", "generation"])),
            "purpose": .string(purpose), "machine": machine,
        ], route: path) {
            let fresh = try await Self.read(client, entry: entry)
            guard fresh.record == record else { throw WatchIssue.changed }
        }
    }

    func approvalMachine(purpose: String, useRequestedCapabilities: Bool, localHost: MachineHost? = nil) throws -> WatchValue {
        var machine = record["machine"]
        guard localHost == nil || (purpose == "machine_enroll" && canEnrollThisMac && localHost?.platform == "macos") else {
            throw ClientError.invalidRequest
        }
        if purpose.hasPrefix("machine_") {
            let providers = try machine.requireArray("providers")
            let ordered = providers.compactMap(\.string).sorted()
            let workspaces = try machine.requireArray("workspaces")
            guard !ordered.isEmpty, ordered.count == providers.count, Set(ordered).count == ordered.count,
                  workspaces.isEmpty || entry.id.project == nil ||
                    workspaces.contains(where: { $0["project_id"].string.opaqueID == entry.id.project.opaqueID })
            else { throw ClientError.invalidResponse }
            let full = purpose == "machine_enroll" && !useRequestedCapabilities
            let normalized = try workspaces.map { try normalizedWorkspace($0, full: full) }
            var fields: [String: WatchValue] = [
                "providers": .array(ordered.map(WatchValue.string)), "workspaces": .array(normalized),
            ]
            if let host = try enrollmentHost(purpose, localHost: localHost) { fields["host"] = .object(host.fields) }
            machine = .object(fields)
        } else if machine != .null {
            throw ClientError.invalidResponse
        }
        return machine
    }

    private func enrollmentHost(_ purpose: String, localHost: MachineHost?) throws -> MachineHost? {
        guard purpose == "machine_enroll" else { return nil }
        if let localHost { return localHost }
        let projected = record["machine"]["host"]
        return projected == .null ? nil : try MachineHost(wire: projected)
    }

    private func normalizedWorkspace(_ workspace: WatchValue, full: Bool) throws -> WatchValue {
        guard Set(workspace.fields.keys) == ["id", "project_id", "root_ref", "root_fingerprint",
                                              "binding_scope", "permission", "capabilities"],
              EvidenceTarget.isDigest(workspace["root_fingerprint"].string),
              workspace["permission"].string.map({ ["read", "write"].contains($0) }) == true
        else { throw ClientError.invalidResponse }
        let capabilities = try workspace.requireArray("capabilities")
        let sorted = capabilities.compactMap(\.string).sorted()
        guard sorted.count == capabilities.count, AgentCapabilities.accepts(sorted) else {
            throw ClientError.invalidResponse
        }
        var fields = workspace.fields
        fields["capabilities"] = .array((full ? AgentCapabilities.full : sorted).map(WatchValue.string))
        return .object(fields)
    }

    func send(using client: ChecklistClient, scope: InstallationScope,
              useRequestedCapabilities: Bool = false, localHost: MachineHost? = nil) async throws -> (OwnerResult, PairingHandoff?) {
        let action = try action(client: client, useRequestedCapabilities: useRequestedCapabilities, localHost: localHost)
        do {
            let receipt = try await action.submit(using: client, scope: scope)
            return (try OwnerResult(receipt), receipt.pairingHandoff)
        } catch ClientError.outcomeUnknown(let id) {
            return (.pending(id), nil)
        }
    }
}
