import ChecklistOwner
import ChecklistTransport
import Foundation

struct BackupRow: Identifiable, Equatable {
    let id: String
    let state: String
    let keepReasons: [String]
    let prune: Bool
    let historicalProtection: Bool

    init?(_ value: WatchValue) {
        guard let id = value["backup_id"].string, !id.isEmpty, let state = value["state"].string,
              let prune = value["prune"].bool else { return nil }
        self.id = id
        self.state = state
        keepReasons = value["keep_reasons"].array.compactMap(\.string)
        self.prune = prune
        historicalProtection = value["upgrade_protection"].string == "historical"
    }

    var available: Bool { state == "complete" }
    var pinned: Bool { keepReasons.contains("owner_pinned") }

    var summary: String {
        ([state.replacingOccurrences(of: "_", with: " ").capitalized] +
            keepReasons.map { $0.replacingOccurrences(of: "_", with: " ").capitalized }).joined(separator: " · ")
    }

    func pin(set pinned: Bool, retireHistoricalProtection: Bool = false) throws -> StorageIntent {
        guard !retireHistoricalProtection || (historicalProtection && !pinned) else { throw ClientError.stale }
        return try StorageIntent("backup_pin", key: id, fields: [
            "backup_id": .string(id), "pinned": .boolean(pinned),
            "retire_upgrade_protection": .boolean(retireHistoricalProtection)
        ])
    }
}

struct BackupPlan: Equatable {
    let digest: String
    let rows: [BackupRow]
    let eligible: Int64
    let incomplete: Bool

    init?(_ data: WatchValue, incomplete: Bool, latestVerified: String?) {
        let snapshots = data["snapshots"].array
        rows = snapshots.compactMap(BackupRow.init)
        guard let digest = data["preview_sha256"].string, digest.isBackupDigest,
              let eligible = data["prune_count"].integer,
              rows.count == snapshots.count, Int64(rows.filter(\.prune).count) == eligible,
              rows.allSatisfy({ !$0.prune || ($0.keepReasons.isEmpty && $0.id != latestVerified) }) else { return nil }
        self.digest = digest
        self.eligible = eligible
        self.incomplete = incomplete
    }

    func apply() throws -> StorageIntent {
        guard eligible > 0 else { throw ClientError.stale }
        return try StorageIntent(incomplete ? "backup_incomplete_retire" : "backup_prune",
                                 fields: ["preview_sha256": .string(digest)])
    }
}

struct BackupRestorePreview: Equatable, Identifiable {
    let backup: String
    let digest: String
    let facts: WatchValue
    var id: [String] { [backup, digest] }

    init?(_ data: WatchValue, backup: String, digest: String) {
        guard digest.isBackupDigest, data["backup_id"].string == backup,
              data["manifest_sha256"].string == digest, data["state"].string == "complete",
              data["existing_store_preserved"].bool == true else { return nil }
        self.backup = backup
        self.digest = digest
        facts = data
    }

    func prepare() throws -> StorageIntent {
        try StorageIntent("restore_create", key: backup,
                          fields: ["backup_id": .string(backup), "manifest_sha256": .string(digest)],
                          check: .init(path: ["v1", "backups", backup], field: ["manifest_sha256"], value: .string(digest)))
    }
}

extension String {
    var isBackupDigest: Bool {
        utf8.count == 64 && utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
}
