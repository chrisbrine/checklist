import Foundation

package struct OwnerInstallation: Codable, Equatable, Sendable {
    let origin: ServerOrigin
    let serverID: String
    let incarnation: String
    let authorityEpoch: String

    init(origin: ServerOrigin, service: ServiceIdentity) {
        self.init(origin: origin, serverID: service.serverID,
                  incarnation: service.incarnation, authorityEpoch: service.authorityEpoch)
    }

    package init(origin: ServerOrigin, serverID: String, incarnation: String, authorityEpoch: String) {
        self.origin = origin
        self.serverID = serverID
        self.incarnation = incarnation
        self.authorityEpoch = authorityEpoch
    }

    var account: String { ["owner", origin.description, serverID, incarnation, authorityEpoch].joined(separator: "\n") }

    func matches(_ scope: InstallationScope) -> Bool {
        origin == scope.origin && serverID.opaqueID == scope.serverID.opaqueID &&
            incarnation.opaqueID == scope.incarnation.opaqueID && authorityEpoch == scope.authorityEpoch
    }
}

struct OwnerDeviceRecord: Codable {
    struct Key: Codable, Equatable {
        let publicKey: Data
        let sealedReference: Data
    }

    var key: Key?
    var binding: OwnerBinding?
    var preparedIssuer: String?

    mutating func authenticate(_ binding: OwnerBinding) throws {
        guard preparedIssuer.map({ $0 == binding.scope.issuer && binding.scope.issuerGeneration == "1" }) != false
        else { throw ClientError.stale }
        self.binding = binding
        preparedIssuer = nil
    }
}

struct OwnerDeviceStore: Sendable {
    let files: any PrivateStorage

    func prepare(
        _ installation: OwnerInstallation, issuer: String, replacing: Bool, makeKey: () throws -> OwnerDeviceRecord.Key
    ) throws -> OwnerDeviceRecord.Key {
        guard issuer.isWireUUID, try pinned(installation.origin) == nil else { throw ClientError.stale }
        let record = try update(installation) { record in
            guard record.binding == nil,
                  record.key == nil || (replacing && record.preparedIssuer != nil) else {
                throw ClientError.fileStore(EEXIST)
            }
            record.key = try makeKey()
            record.preparedIssuer = issuer
        }
        guard let key = record.key else { throw ClientError.pairingRequired }
        return key
    }

    func read(_ installation: OwnerInstallation) throws -> OwnerDeviceRecord? {
        try decode(files.read(installation.account), for: installation)
    }

    @discardableResult
    func update(_ installation: OwnerInstallation, _ change: (inout OwnerDeviceRecord) throws -> Void)
        throws -> OwnerDeviceRecord {
        var record = OwnerDeviceRecord()
        try files.update(installation.account) { previous in
            record = try decode(previous, for: installation) ?? .init()
            try change(&record)
            return try JSONEncoder().encode(record)
        }
        return record
    }

    func forgetRefresh(_ binding: OwnerBinding, installation: OwnerInstallation) throws -> OwnerBinding {
        var updated = binding
        updated.refresh = nil
        try update(installation) { record in
            guard record.binding?.scope == binding.scope, record.binding?.refresh == binding.refresh else {
                throw ClientError.stale
            }
            record.binding = updated
        }
        return updated
    }

    func binding(for installation: OwnerInstallation, current: OwnerInstallation?) throws -> OwnerBinding? {
        let pin = try pinned(installation.origin)
        guard (current ?? installation) == installation, (pin ?? installation) == installation else {
            throw ClientError.identityChanged
        }
        guard let record = try read(installation) else { return nil }
        if let issuer = record.preparedIssuer {
            guard record.key != nil, record.binding == nil, issuer.isWireUUID else {
                throw ClientError.credentialMismatch
            }
            return OwnerBinding(scope: InstallationScope(
                origin: installation.origin, serverID: installation.serverID, incarnation: installation.incarnation,
                authorityEpoch: installation.authorityEpoch, issuer: issuer, issuerGeneration: "1"
            ), refresh: nil)
        }
        return pin == installation ? record.binding : nil
    }

    func pinned(_ origin: ServerOrigin) throws -> OwnerInstallation? {
        guard let data = try files.read(pinAccount(origin)) else { return nil }
        let pin = try JSONDecoder().decode(OwnerInstallation.self, from: data)
        guard pin.origin == origin else { throw ClientError.credentialMismatch }
        return pin
    }

    func pin(_ installation: OwnerInstallation, confirmingReplacement: Bool = false) throws {
        try files.update(pinAccount(installation.origin)) { previous in
            if !confirmingReplacement, let previous,
               try JSONDecoder().decode(OwnerInstallation.self, from: previous) != installation {
                throw ClientError.identityChanged
            }
            return try JSONEncoder().encode(installation)
        }
    }

    private func pinAccount(_ origin: ServerOrigin) -> String { "pin:" + origin.description }

    private func decode(_ data: Data?, for installation: OwnerInstallation) throws -> OwnerDeviceRecord? {
        guard let data else { return nil }
        let record = try JSONDecoder().decode(OwnerDeviceRecord.self, from: data)
        if let binding = record.binding, !installation.matches(binding.scope) { throw ClientError.credentialMismatch }
        return record
    }
}

extension ChecklistClient {
    package func finishImportedOwner(installation expected: OwnerInstallation, issuer: String, project: String? = nil) async throws {
        let observed = try await probe()
        guard OwnerInstallation(origin: origin, service: observed.service) == expected, binding?.scope.issuer == issuer,
              binding?.scope.issuerGeneration == "1" else { throw ClientError.credentialMismatch }
        try await restoreOwnerAccess()
        if let project { try await readCutoverProject(project) }
        _ = try await read(.init(["v1", "workspace", "bootstrap"]))
    }

    func readCutoverProject(_ project: String) async throws {
        let taxonomy = try await read(.init(["v1", "projects", project, "taxonomy"],
                                            projectID: project, reusable: false))
        guard try taxonomy.decode(CutoverTaxonomy.self).revision > 0 else { throw ClientError.invalidResponse }
    }
}

private struct CutoverTaxonomy: Decodable {
    let revision: Int64
}
