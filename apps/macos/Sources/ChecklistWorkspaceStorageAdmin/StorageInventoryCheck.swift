import ChecklistPreferences
import ChecklistTransport
import Foundation

extension StorageVisit {
    // Backup detail authenticates the manifest only. The signed inventory is
    // the existing owner projection that also carries pin, protection and revision.
    func checkInventory(for selected: BackupRow, incomplete: Bool) async throws {
        let preview = try StorageIntent(incomplete ? "backup_incomplete_preview" : "backup_prune_preview")
        try await validate()
        guard try await client.featureCommand(for: preview.intent.target) == nil else { throw ClientError.stale }
        let result: StorageResult
        do {
            let receipt = try await client.sendOwnerCommand(preview.intent, feature: preview.feature()) { [self] in
                try await validate()
            }
            result = try await awaitInventory(receipt)
            try await validate()
            try await client.retireFeature(preview.intent.target, commandID: result.command)
        } catch {
            try await validate()
            if pending == nil { pending = try await resumePending() }
            throw ClientError.stale
        }
        try await validate()
        guard result.succeeded,
              let inventory = BackupPlan(result.data, incomplete: incomplete, latestVerified: health?.verifiedBackup?.backup),
              result.data["snapshot_count"].integer == Int64(inventory.rows.count),
              let current = inventory.rows.first(where: { $0.id.opaqueID == selected.id.opaqueID }),
              current == selected else { throw ClientError.stale }
    }

    private func awaitInventory(_ initial: CommandReceipt) async throws -> StorageResult {
        var result = StorageResult(initial)
        // Only wait on this preview. A slow or lost reply remains in the
        // journal for Check progress and never resumes a pin automatically.
        for delay in [100, 200, 400, 800, 1_600, 2_000] where result.pending {
            try await Task.sleep(for: .milliseconds(delay))
            try await validate()
            guard let next = try await client.recoverCommand(initial.id) else { throw ClientError.stale }
            result = StorageResult(next)
        }
        guard !result.pending else { throw ClientError.stale }
        return result
    }
}
