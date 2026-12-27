import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

extension StorageVisit {
    func home() async throws -> StoragePage {
        project = nil
        settings = nil
        plan = nil
        backup = nil
        restore = nil
        health = try await storage.storageStatus()
        try await validate()
        retention = try await storage.optionalRead("backup_retention_status") ?? .null
        try await validate()
        var page = StoragePage("Storage and backups", healthGroup())
        if let attention = health?.attention {
            var warning = StorageGroup(title: "Backup needs attention",
                detail: "A required file is missing. Review the affected ticket before the next backup.",
                tone: "warning", actions: attention.links.compactMap { linkAction($0.id) } + ["dismiss_warning"])
            warning.add("Backup", attention.id)
            page.display.groups.insert(warning, at: 0)
        }
        try await addRetention(to: &page)
        var actions = projects.contains(where: { !$0.archived }) ? ["show_projects"] : []
        if !projects.isEmpty { actions.append("check_catalog") }
        let detail = actions.isEmpty ? "No projects available." : nil
        page.append(.init(title: "Projects", detail: detail, actions: actions))
        return page
    }

    private func healthGroup() -> StorageGroup {
        var group = StorageGroup(title: "Storage health", actions: ["create_backup", "refresh"])
        guard let health else {
            group.detail = "Health details unavailable."
            return group
        }
        group.add("Latest backup", health.latest["state"].string?.storageLabel ?? "None recorded")
        group.show(health.latest, ["failure_code"])
        group.add("Last verified backup", health.verifiedBackup?.time.formatted(date: .abbreviated, time: .shortened))
        group.add("Last rehearsal", health.rehearsal?.time.formatted(date: .abbreviated, time: .shortened))
        group.add("Automatic backups", health.automaticStatus)
        group.add("Next backup", health.nextRun?.formatted(date: .abbreviated, time: .shortened))
        group.add("Managed files", health.managedBytes.map { ByteCountFormatter.string(fromByteCount: $0, countStyle: .file) })
        group.add("Retained backups", health.retainedBytes.map { ByteCountFormatter.string(fromByteCount: $0, countStyle: .file) })
        return group
    }

    private func addRetention(to page: inout StoragePage) async throws {
        var group = StorageGroup(title: "Retention", actions: ["preview_prune", "preview_incomplete"])
        group.show(retention, ["automatic_prune", "pin_count", "prune_pending", "retry_due"])
        group.show(retention["last_result"], ["status", "moved_count", "retained_count", "occurred_at"])
        if !retention["history"].array.isEmpty { group.actions.append("show_history") }
        if let count = retention["backup_keep_count"].integer {
            group.editor = "edit_retention"
            group.values = try await restored("edit_retention", fallback: ["keep": String(count)])
            group.actions.append("save_retention")
            page.edit(group, limits: ["keep": 10])
        } else {
            group.detail = "Retention rule unavailable."
            page.append(group)
        }
    }

    func retentionHistory(_ offset: Int) -> StoragePage {
        var page = StoragePage("Retention history", .init(title: "Automatic pruning"))
        let items = retention["history"].array.map { row in
            let title = row["occurred_at"].display ?? "Run"
            let detail = [row["status"].display, row["moved_count"].display.map { "\($0) moved" }, row["error_code"].display]
            return (StorageRow(title: title, detail: detail.compactMap { $0 }.joined(separator: " · ")), nil as StorageChoice?)
        }
        page.list(.init(title: "Results"), items: items, page: offset)
        return page
    }

    func projectList(_ purpose: StorageDestination, offset: Int) -> StoragePage {
        project = nil
        let title: String = switch purpose {
        case .settings: "Project storage"
        case .export: "Export from backup"
        case .catalog: "Historical catalogs"
        }
        var page = StoragePage(title, .init(title: "Choose a project"))
        let items = projects.filter { purpose == .catalog || !$0.archived }.map {
            (StorageRow(title: $0.name, detail: $0.archived ? "Archived" : ""), StorageChoice.project($0) as StorageChoice?)
        }
        page.list(.init(title: "Projects", selection: "select_project"), items: items, page: offset)
        return page
    }

    func inventory(_ offset: Int) throws -> StoragePage {
        guard let plan else { throw ClientError.stale }
        let title = plan.incomplete ? "Incomplete backups" : "Retained backups"
        var summary = StorageGroup(title: "\(plan.eligible) eligible to retire")
        summary.add("Preview digest", plan.digest)
        var page = StoragePage(title, summary)
        let items = plan.rows.map { row -> (StorageRow, StorageChoice?) in
            let label = row.prune ? "Retire" : "Keep"
            return (.init(title: row.id, detail: "\(label) · \(row.summary)"), .backup(row))
        }
        let extra = orphans.map { row -> (StorageRow, StorageChoice?) in
            (.init(title: row["operation_id"].display ?? "Capture", detail: "Unrecorded · Kept"), nil)
        }
        var group = StorageGroup(title: "Reviewed copies", selection: "select_backup")
        if plan.eligible > 0 && (offset + 1) * StoragePage.limit >= items.count + extra.count {
            group.actions = [plan.incomplete ? "retire_incomplete" : "apply_prune"]
        }
        page.list(group, items: items + extra, page: offset)
        return page
    }

    func backupPage() async throws -> StoragePage {
        guard let backup else { throw ClientError.stale }
        var group = StorageGroup(title: backup.summary)
        group.add("Backup", backup.id)
        group.actions = [backup.pinned ? "unpin_backup" : "pin_backup"]
        if backup.canRetireProtection(latestVerified: health?.verifiedBackup?.backup) {
            group.actions.append("retire_protection")
        }
        if backup.available {
            detail = try await storage.read(["v1", "backups", backup.id])
            try await validate()
            try verifyBackup(backup, record: detail)
            group.show(detail, ["captured_at", "verified_at", "manifest_sha256", "object_count", "logical_bytes"])
            group.actions += ["refresh", "preview_restore"]
        } else {
            group.add("Manifest", backup.digest)
        }
        var page = StoragePage("Backup details", group)
        if backup.available && projects.contains(where: { !$0.archived }) {
            var portable = StorageGroup(title: "Portable export", detail: project?.name, actions: ["select_export"])
            if project != nil { portable.actions.append("export_backup") }
            page.append(portable)
        }
        return page
    }

    func verifyBackup(_ row: BackupRow, record: WatchValue) throws {
        guard record["backup_id"].string.opaqueID == row.id.opaqueID, record["status"].string == "complete",
              record["verified_at"].string?.isEmpty == false,
              let digest = record["manifest_sha256"].string, digest.isBackupDigest,
              row.digest == nil || digest == row.digest else { throw ClientError.stale }
    }

    func restorePage(_ offset: Int) throws -> StoragePage {
        guard let restore else { throw ClientError.stale }
        var summary = StorageGroup(title: "Verified backup", detail: "The restored copy is isolated. The active store stays unchanged.")
        summary.add("Backup", restore.backup)
        summary.show(restore.facts, ["manifest_sha256", "captured_at", "verified_at", "project_count", "managed_files",
                                     "managed_bytes", "unavailable_count", "external_reference_count"])
        var page = StoragePage("Restore preview", summary)
        let rows = previewRows(restore.facts)
        var group = StorageGroup(title: "Contents")
        if (offset + 1) * StoragePage.limit >= rows.count { group.actions = ["prepare_restore"] }
        page.list(group, items: rows.map { ($0, nil) }, page: offset)
        return page
    }

    private func previewRows(_ facts: WatchValue) -> [StorageRow] {
        var rows = facts["projects"].array.map { StorageRow(title: $0.text("name", "id") ?? "Unnamed", detail: "Project") }
        for key in facts["record_families"].fields.keys.sorted() {
            rows.append(StorageRow(title: key.storageLabel, detail: facts["record_families"][key].display ?? ""))
        }
        for record in facts["unavailable"].array {
            rows.append(StorageRow(title: record["reason"].display ?? "Unavailable", detail: record["authority"].display ?? ""))
        }
        return rows
    }
}
