import ChecklistPreferences
import ChecklistTransport
import Foundation

/// A proposal receives no arguments. Build a fresh owner intent from
/// native state, and describe this exact change outside the web view.
struct StorageChange: Sendable {
    let target: StorageIntent
    let title: String
    let detail: String
    let review: String?

    init(_ target: StorageIntent, _ title: String, _ detail: String, review: String? = nil) {
        self.target = target
        self.title = title
        self.detail = detail
        self.review = review
    }
}

extension StorageVisit {
    func makeChange(_ name: String) throws -> StorageChange {
        switch name {
        case "create_backup":
            return try .init(StorageIntent("backup_create"), "Create verified backup?", "Back up this installation on the server.")
        case "preview_prune", "preview_incomplete":
            let method = name == "preview_prune" ? "backup_prune_preview" : "backup_incomplete_preview"
            return try .init(StorageIntent(method), "Inspect backups?", "Check the retained copies. No files will move.")
        case "apply_prune", "retire_incomplete": return try pruneChange(name)
        case "save_retention":
            guard let count = try fields("edit_retention")["keep"].flatMap(Int32.init),
                  let previous = retention["backup_keep_count"].integer else { throw ClientError.invalidRequest }
            return try .init(.retention(keep: count, previous: previous), "Save retention rule?",
                             "Keep \(count) verified backups instead of \(previous). A decrease queues pruning.")
        case "dismiss_warning":
            guard let warning = health?.attention else { throw ClientError.stale }
            return try .init(warning.dismiss(), "Dismiss backup alert?", "Backup \(warning.id) stays in the failure history.")
        case "pin_backup", "unpin_backup", "retire_protection": return try pinChange(name)
        case "preview_restore", "prepare_restore", "export_backup": return try recoveryChange(name)
        default: return try projectChange(name)
        }
    }

    private func pruneChange(_ name: String) throws -> StorageChange {
        guard let plan, plan.incomplete == (name == "retire_incomplete") else { throw ClientError.stale }
        let ids = plan.rows.filter(\.prune).map(\.id)
        return try .init(plan.apply(), "Retire \(ids.count) reviewed backups?",
                         "Only these copies will move to Trash.\nPreview SHA-256\n\(plan.digest)",
                         review: ids.joined(separator: "\n"))
    }

    private func pinChange(_ name: String) throws -> StorageChange {
        guard let backup, backup.hasPinEvidence else { throw ClientError.stale }
        let pin = name == "pin_backup", retire = name == "retire_protection"
        guard retire || pin != backup.pinned else { throw ClientError.stale }
        let intent = try backup.pin(set: pin, retireHistoricalProtection: retire,
                                    scope: scope, latestVerified: health?.verifiedBackup?.backup)
        let title = retire ? "Retire historical protection and remove the pin?" : (pin ? "Pin backup?" : "Unpin backup?")
        let detail = "Checklist will recheck the inventory before signing. Pruning still requires a new preview."
        return .init(intent, title, "Backup \(backup.id)\n\(backup.summary)\n\(detail)")
    }

    private func recoveryChange(_ name: String) throws -> StorageChange {
        guard let id = backup?.id, let digest = detail["manifest_sha256"].string, digest.isBackupDigest else {
            throw ClientError.stale
        }
        let manifest = "Backup \(id)\nManifest SHA-256\n\(digest)"
        if name == "prepare_restore" {
            guard let restore, restore.backup.opaqueID == id.opaqueID, restore.digest == digest else { throw ClientError.stale }
            let info = "The active store stays unchanged. Recovery requires a new installation identity."
            return try .init(restore.prepare(), "Prepare an isolated restored copy?", "\(manifest)\n\(info)")
        }
        if name == "export_backup" {
            let project = try allowedProject(projectKey())
            let intent = try StorageIntent(backup: id, project: project.id, fields: ["format_version": .integer(1)])
            return .init(intent, "Export \(project.name) from this backup?", manifest)
        }
        let intent = try StorageIntent("restore_preview", key: id, fields: ["backup_id": .string(id)])
        return .init(intent, "Verify an isolated copy for restore?", manifest)
    }

    private func projectChange(_ name: String) throws -> StorageChange {
        switch name {
        case "save_archive", "save_cleanup": return try policyChange(archive: name == "save_archive")
        case "export_project":
            let selected = try allowedProject(projectKey())
            return try .init(StorageIntent("export_project", project: selected.id), "Export \(selected.name)?",
                             "Prepare the current project’s portable data.")
        case "record_missing":
            guard let missing, let path = missing.row.data["relative_path"].display else { throw ClientError.stale }
            return try .init(missing.settle(), "Record this file as missing?",
                             "\(missing.row.family.storageLabel) · \(missing.row.record)\n\(path)\nThe loss stays in the receipt.")
        default: return try jobChange(name)
        }
    }

    private func jobChange(_ name: String) throws -> StorageChange {
        switch name {
        case "cancel_job", "retry_job":
            guard case .job(let task, let key) = screen else { throw ClientError.stale }
            let retry = name == "retry_job"
            let intent = try TicketStorageIntent.job(project: projectKey(), ticket: task, observed: job, retry: retry)
            return .init(intent, retry ? "Retry cleanup?" : "Cancel remaining cleanup?", "Ticket \(task) · Job \(key)")
        case "undo_archive":
            guard case .jobs(let task) = screen else { throw ClientError.stale }
            let intent = try TicketStorageIntent.undo(project: projectKey(), ticket: task, observed: ticket)
            return .init(intent, "Undo archive?", "Reopen \(task) and cancel any cleanup the server can still stop.")
        default: throw ClientError.invalidRequest
        }
    }

    func verify(_ change: StorageChange) async throws {
        let intent = change.target.intent
        try await validate(intent.target.projectID)
        try await change.target.verify(using: storage)
        try await validate(intent.target.projectID)
        switch intent.method {
        case "backup_pin", "backup_prune", "backup_incomplete_retire":
            let fresh = try await storage.storageStatus()
            try await validate()
            guard fresh?.verifiedBackup?.backup.opaqueID == health?.verifiedBackup?.backup.opaqueID,
                  fresh?.latest == health?.latest else { throw ClientError.stale }
            if intent.method == "backup_pin" { try await verifyPin() }
        case "restore_create", "restore_preview", "backup_export": try await checkDetail()
        case "export_project":
            guard let project, let settings, let fresh = try await storage.projectSettings(project.id),
                  fresh.value["revision"] == settings.value["revision"] else { throw ClientError.stale }
        default: break
        }
        try await validate(intent.target.projectID)
    }

    private func verifyPin() async throws {
        guard let backup, backup.hasPinEvidence, let plan, plan.rows.contains(backup) else { throw ClientError.stale }
        if backup.available { try await checkDetail() }
        try await checkInventory(for: backup, incomplete: plan.incomplete)
    }

    private func checkDetail() async throws {
        guard let backup else { throw ClientError.stale }
        let fresh = try await storage.read(["v1", "backups", backup.id])
        try verifyBackup(backup, record: fresh)
        guard fresh["manifest_sha256"] == detail["manifest_sha256"] else { throw ClientError.stale }
    }
}
