import ChecklistOwner
import ChecklistTransport
import Foundation

package struct BackupRow: Identifiable, Equatable {
    package let id: String
    package let state: String
    package let keepReasons: [String]
    package let prune: Bool
    let upgradeProtection: WatchValue?
    package let digest: String?
    package let revision: Int64?
    package let hasPinEvidence: Bool

    package init?(_ value: WatchValue) {
        guard let id = value["backup_id"].string, !id.isEmpty, let state = value["state"].string,
              let prune = value["prune"].bool else { return nil }
        self.id = id
        self.state = state
        keepReasons = value["keep_reasons"].array.compactMap(\.string)
        self.prune = prune
        upgradeProtection = value.fields["upgrade_protection"]
        digest = value["manifest_sha256"].string
        revision = value["revision"].integer
        hasPinEvidence = Self.hasPinEvidence(value)
    }

    private static func hasPinEvidence(_ value: WatchValue) -> Bool {
        guard let revision = value["revision"].integer, revision > 0,
              case .array(let reasons) = value["keep_reasons"], reasons.allSatisfy({ $0.string != nil }),
              let protection = value.fields["upgrade_protection"] else { return false }
        return protection == .null || protection.string != nil
    }

    package var available: Bool { state == "complete" }
    package var pinned: Bool { keepReasons.contains("owner_pinned") }
    var historicalProtection: Bool { upgradeProtection?.string == "historical" }

    package var summary: String {
        ([state.replacingOccurrences(of: "_", with: " ").capitalized] +
            keepReasons.map { $0.replacingOccurrences(of: "_", with: " ").capitalized }).joined(separator: " · ")
    }

    package func pin(set pinned: Bool, retireHistoricalProtection: Bool = false,
             scope: InstallationScope? = nil, latestVerified: String? = nil) throws -> StorageIntent {
        guard !retireHistoricalProtection || (!pinned && canRetireProtection(latestVerified: latestVerified)) else {
            throw ClientError.stale
        }
        return try StorageIntent("backup_pin", key: id, fields: [
            "backup_id": .string(id), "pinned": .boolean(pinned),
            "retire_upgrade_protection": .boolean(retireHistoricalProtection)
        ], check: .init(scope: scope, receipt: retireHistoricalProtection ? .historicalProtectionRetired(id) : nil))
    }

    package func canRetireProtection(latestVerified: String?) -> Bool {
        historicalProtection && id.opaqueID != latestVerified.opaqueID && !keepReasons.contains("latest_verified")
    }

    package func eligible(incomplete: Bool, latestVerified: String?) -> Bool {
        guard prune else { return true }
        guard id.opaqueID != latestVerified.opaqueID, keepReasons.isEmpty,
              upgradeProtection == nil || upgradeProtection == .null else { return false }
        guard incomplete else { return true }
        return state == "incomplete" && upgradeProtection == .null &&
            UUID(uuidString: id)?.uuidString.lowercased() == id && digest?.isBackupDigest == true &&
            revision.map { $0 > 0 } == true
    }
}

package struct BackupPlan: Equatable {
    package let digest: String
    package let rows: [BackupRow]
    package let eligible: Int64
    package let incomplete: Bool
    let scope: InstallationScope?

    package init?(_ data: WatchValue, incomplete: Bool, latestVerified: String?, scope: InstallationScope? = nil) {
        guard case .array(let snapshots) = data["snapshots"] else { return nil }
        rows = snapshots.compactMap(BackupRow.init)
        guard let digest = data["preview_sha256"].string, digest.isBackupDigest,
              let eligible = data["prune_count"].integer,
              rows.count == snapshots.count, Set(rows.map { $0.id.opaqueID }).count == rows.count,
              Int64(rows.filter(\.prune).count) == eligible,
              rows.allSatisfy({ $0.eligible(incomplete: incomplete, latestVerified: latestVerified) }) else { return nil }
        self.digest = digest
        self.eligible = eligible
        self.incomplete = incomplete
        self.scope = scope
    }

    package func apply() throws -> StorageIntent {
        guard eligible > 0 else { throw ClientError.stale }
        return try StorageIntent(incomplete ? "backup_incomplete_retire" : "backup_prune",
                                 fields: ["preview_sha256": .string(digest)], check: .init(scope: scope))
    }
}

package struct BackupRestorePreview: Equatable, Identifiable {
    package let backup: String
    package let digest: String
    package let facts: WatchValue
    package var id: [String] { [backup, digest] }

    package init?(_ data: WatchValue, backup: String, digest: String) {
        guard digest.isBackupDigest, data["backup_id"].string == backup,
              data["manifest_sha256"].string == digest, data["state"].string == "complete",
              data["existing_store_preserved"].bool == true else { return nil }
        self.backup = backup
        self.digest = digest
        facts = data
    }

    package func prepare() throws -> StorageIntent {
        try StorageIntent("restore_create", key: backup,
                          fields: ["backup_id": .string(backup), "manifest_sha256": .string(digest)],
                          check: .init(path: ["v1", "backups", backup], field: ["manifest_sha256"], value: .string(digest)))
    }
}

extension String {
    package var isBackupDigest: Bool {
        utf8.count == 64 && utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
}
