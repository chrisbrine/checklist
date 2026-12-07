import ChecklistTransport

enum StorageReceiptCheck: Sendable {
    case backupDismissed(String)
    case historicalProtectionRetired(String)
    case historicalLoss(StorageLossReceipt)

    func matches(_ data: WatchValue) -> Bool {
        switch self {
        case .backupDismissed(let id):
            data["failure_id"].string.opaqueID == id.opaqueID && data["dismissed"].bool == true
        case .historicalProtectionRetired(let id):
            data["backup_id"].string.opaqueID == id.opaqueID && data["pinned"].bool == false &&
                data.fields["upgrade_protection"] == .null
        case .historicalLoss(let loss):
            loss.matches(data)
        }
    }
}

struct StorageLossReceipt: Sendable {
    let row: WatchValue

    func matches(_ data: WatchValue) -> Bool {
        let identity = ["family", "record_id", "relative_path"]
        let loss = data["loss"]
        return data["state"].string == "settled" && data["revision"] == row["revision"] &&
            data["project_id"] == .null && data["settlement_available"].bool == false &&
            identity.allSatisfy { data[$0] == row[$0] && loss[$0] == row[$0] } &&
            loss["found_at"].storageID != nil && loss["last_known_sha256"].string?.isBackupDigest == true &&
            loss["last_known_size"].integer.map { $0 >= 0 } == true
    }
}
