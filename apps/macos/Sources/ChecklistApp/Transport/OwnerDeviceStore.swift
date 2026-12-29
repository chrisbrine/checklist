import Foundation
import os

package struct OwnerInstallation: Codable, Equatable, Sendable {
    let origin: ServerOrigin, serverID: String, incarnation: String, authorityEpoch: String

    init(origin: ServerOrigin, service: ServiceIdentity) {
        self.init(origin: origin, serverID: service.serverID, incarnation: service.incarnation, authorityEpoch: service.authorityEpoch)
    }
    package init(origin: ServerOrigin, serverID: String, incarnation: String, authorityEpoch: String) {
        (self.origin, self.serverID, self.incarnation, self.authorityEpoch) = (origin, serverID, incarnation, authorityEpoch)
    }
    var account: String { ["owner", origin.description, serverID, incarnation, authorityEpoch].joined(separator: "\n") }
    func matches(_ scope: InstallationScope) -> Bool {
        origin == scope.origin && serverID.opaqueID == scope.serverID.opaqueID &&
            incarnation.opaqueID == scope.incarnation.opaqueID && authorityEpoch == scope.authorityEpoch
    }
}

struct OwnerDeviceRecord: Codable, Sendable {
    struct Key: Codable, Equatable, Sendable { let publicKey: Data; let sealedReference: Data }
    var key: Key?, binding: OwnerBinding?, preparedIssuer: String?

    mutating func authenticate(_ binding: OwnerBinding) throws {
        guard preparedIssuer.map({ $0 == binding.scope.issuer && binding.scope.issuerGeneration == "1" }) != false else { throw ClientError.stale }
        self.binding = binding; preparedIssuer = nil
    }
}

enum OwnerStoreEpoch {
    private static let lock = OSAllocatedUnfairLock(initialState: UInt64(0))
    static var current: UInt64 { lock.withLock { $0 } }
    @discardableResult static func bump() -> UInt64 { lock.withLock { $0 &+= 1; return $0 } }
}

private final class OwnerStoreSlot<Key: Hashable & Sendable, Value: Sendable>: @unchecked Sendable {
    private struct Snapshot: Sendable { var epoch: UInt64 = 0; var values: [Key: (stamp: PrivateStorageStamp, value: Value?)] = [:] }
    private let state = OSAllocatedUnfairLock(initialState: Snapshot())

    func read(_ key: Key, stamp: PrivateStorageStamp) -> Value?? {
        let current = OwnerStoreEpoch.current
        return state.withLock { state in
            guard state.epoch == current, let hit = state.values[key], hit.stamp == stamp else { return nil }
            return hit.value
        }
    }

    func store(_ value: Value?, for key: Key, stamp: PrivateStorageStamp, epoch: UInt64, requireCurrentEpoch: Bool) {
        state.withLock { state in
            if requireCurrentEpoch { guard OwnerStoreEpoch.current == epoch else { return } }
            guard epoch >= state.epoch else { return }
            if state.epoch != epoch { state = Snapshot(epoch: epoch) }
            state.values[key] = (stamp, value)
        }
    }
}

struct OwnerDeviceStore: Sendable {
    let files: any PrivateStorage
    private let records = OwnerStoreSlot<String, OwnerDeviceRecord>()
    private let pins = OwnerStoreSlot<ServerOrigin, OwnerInstallation>()

    init(files: any PrivateStorage) { self.files = files }

    func prepare(_ installation: OwnerInstallation, issuer: String, replacing: Bool, makeKey: () throws -> OwnerDeviceRecord.Key) throws -> OwnerDeviceRecord.Key {
        guard issuer.isWireUUID, try pinned(installation.origin) == nil else { throw ClientError.stale }
        let record = try update(installation) { record in
            guard record.binding == nil, record.key == nil || (replacing && record.preparedIssuer != nil) else { throw ClientError.fileStore(EEXIST) }
            record.key = try makeKey(); record.preparedIssuer = issuer
        }
        guard let key = record.key else { throw ClientError.pairingRequired }
        return key
    }

    func read(_ installation: OwnerInstallation) throws -> OwnerDeviceRecord? {
        if let stamp = files.cacheStamp(installation.account), let hit = records.read(installation.account, stamp: stamp) { return hit }
        let epoch = OwnerStoreEpoch.current, (raw, stamp) = try files.readStamped(installation.account)
        let decoded = try decode(raw, for: installation)
        if let stamp { records.store(decoded, for: installation.account, stamp: stamp, epoch: epoch, requireCurrentEpoch: true) }
        return decoded
    }

    @discardableResult
    func update(_ installation: OwnerInstallation, _ change: (inout OwnerDeviceRecord) throws -> Void) throws -> OwnerDeviceRecord {
        var record = OwnerDeviceRecord()
        let (stamp, epoch) = try files.updateStamped(installation.account) { previous in
            record = try decode(previous, for: installation) ?? .init(); try change(&record); return try JSONEncoder().encode(record)
        }
        if let stamp { records.store(record, for: installation.account, stamp: stamp, epoch: epoch, requireCurrentEpoch: false) }
        return record
    }

    func forgetRefresh(_ binding: OwnerBinding, installation: OwnerInstallation) throws -> OwnerBinding {
        var updated = binding; updated.refresh = nil
        try update(installation) { record in
            guard record.binding?.scope == binding.scope, record.binding?.refresh == binding.refresh else { throw ClientError.stale }
            record.binding = updated
        }
        return updated
    }

    func binding(for installation: OwnerInstallation, current: OwnerInstallation?) throws -> OwnerBinding? {
        let pin = try pinned(installation.origin)
        guard (current ?? installation) == installation, (pin ?? installation) == installation else { throw ClientError.identityChanged }
        guard let record = try read(installation) else { return nil }
        if let issuer = record.preparedIssuer {
            guard record.key != nil, record.binding == nil, issuer.isWireUUID else { throw ClientError.credentialMismatch }
            return OwnerBinding(scope: InstallationScope(origin: installation.origin, serverID: installation.serverID, incarnation: installation.incarnation,
                                                         authorityEpoch: installation.authorityEpoch, issuer: issuer, issuerGeneration: "1"), refresh: nil)
        }
        return pin == installation ? record.binding : nil
    }

    func pinned(_ origin: ServerOrigin) throws -> OwnerInstallation? {
        let account = pinAccount(origin)
        if let stamp = files.cacheStamp(account), let hit = pins.read(origin, stamp: stamp) { return hit }
        let epoch = OwnerStoreEpoch.current, (data, stamp) = try files.readStamped(account)
        guard let data else {
            if let stamp { pins.store(nil, for: origin, stamp: stamp, epoch: epoch, requireCurrentEpoch: true) }
            return nil
        }
        let pin = try JSONDecoder().decode(OwnerInstallation.self, from: data)
        guard pin.origin == origin else { throw ClientError.credentialMismatch }
        if let stamp { pins.store(pin, for: origin, stamp: stamp, epoch: epoch, requireCurrentEpoch: true) }
        return pin
    }

    func pin(_ installation: OwnerInstallation, confirmingReplacement: Bool = false) throws {
        let account = pinAccount(installation.origin)
        let (stamp, epoch) = try files.updateStamped(account) { previous in
            if !confirmingReplacement, let previous, try JSONDecoder().decode(OwnerInstallation.self, from: previous) != installation {
                throw ClientError.identityChanged
            }
            return try JSONEncoder().encode(installation)
        }
        if let stamp { pins.store(installation, for: installation.origin, stamp: stamp, epoch: epoch, requireCurrentEpoch: false) }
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
        let taxonomy = try await read(.init(["v1", "projects", project, "taxonomy"], projectID: project, reusable: false))
        guard try taxonomy.decode(CutoverTaxonomy.self).revision > 0 else { throw ClientError.invalidResponse }
    }
}

private struct CutoverTaxonomy: Decodable { let revision: Int64 }
