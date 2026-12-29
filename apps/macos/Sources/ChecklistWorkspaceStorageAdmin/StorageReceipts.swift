import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

extension StorageVisit {
    func record(_ result: StorageResult) async throws -> AdminSnapshot {
        guard let request = pending, result.command == request.id else { throw ClientError.stale }
        try await validate(request.target.projectID)
        if result.pending {
            if let current = try await leaveObsoleteWait() { return current }
            receipt = receiptGroup(result)
            return try waiting(result.statusText + ". Check progress for the original operation.")
        }
        if result.succeeded { try await verifyResult(result, for: request) }
        try await validate(request.target.projectID)
        try await retireCommand(for: request, clearDraft: result.succeeded)
        pending = nil
        try await validate(request.target.projectID)
        receipt = receiptGroup(result)
        if result.succeeded {
            try await finish(request, data: result.data)
            if ["task_archive", "cleanup_job_retry", "cleanup_job_cancel"].contains(request.method) {
                owner?.cleanupChanged?()
            }
        } else {
            try await resetPage()
        }
        return try page.snapshot(result.succeeded ? .recorded : .refused, result.statusText)
    }

    private func retireCommand(for request: StoragePending, clearDraft: Bool) async throws {
        guard let scope, let feature = try request.expectedFeature() else { throw ClientError.stale }
        let expected = feature.content
        var matchDraft: (@Sendable (Data) -> Bool)?
        if clearDraft, let expected {
            matchDraft = { data in
                (try? JSONDecoder().decode(StorageDraft.self, from: data))?.submitted == expected
            }
        }
        try await journal(for: feature.scope).retire(
            request.id, matching: expected, in: scope,
            clearingDraft: clearDraft ? feature.scope.storageEditor : nil,
            whenDraftMatches: matchDraft
        )
    }

    private func receiptGroup(_ result: StorageResult) -> StorageGroup {
        var group = StorageGroup(title: "Receipt", tone: "receipt")
        group.add("Operation", result.operation)
        group.show(result.data, ["state", "status", "verified_at", "logical_bytes", "backup_id", "restore_id",
                                 "export_id", "manifest_id", "part_count", "manifest_sha256", "pinned", "record_id",
                                 "moved_count", "retained_count", "backup_keep_count", "revision"])
        group.show(result.data["loss"], ["found_at", "last_known_sha256", "last_known_size"])
        if group.facts.isEmpty { group.detail = result.statusText }
        return group
    }

    private func verifyResult(_ result: StorageResult, for request: StoragePending) async throws {
        let data = result.data, args = request.args
        guard request.original?.target.matchesReceipt(data) != false,
              StorageIntent.matchesHistoricalReceipt(request.method, arguments: args, data: data) else { throw ClientError.integrity }
        switch request.method {
        case "backup_create": try await storage.verifyBackupReceipt(result)
        case "restore_create":
            try checkRestoredCopy(data, args)
        default: try checkStorageReceipt(request.method, data, args)
        }
    }

    private func checkRestoredCopy(_ data: WatchValue, _ args: WatchValue) throws {
        guard data["existing_store_preserved"].bool == true, data["dispatch"].string == "quarantined",
              data["backup_id"] == args["backup_id"], data["manifest_sha256"] == args["manifest_sha256"],
              data["restore_id"].display != nil else { throw ClientError.integrity }
    }

    private func checkStorageReceipt(_ method: String, _ data: WatchValue, _ args: WatchValue) throws {
        switch method {
        case "backup_retention_set":
            guard data["backup_keep_count"] == args["backup_keep_count"] else { throw ClientError.integrity }
        case "backup_pin":
            guard data["backup_id"] == args["backup_id"], data["pinned"] == args["pinned"] else { throw ClientError.integrity }
        case "backup_attention_dismiss":
            guard data["failure_id"] == args["failure_id"], data["dismissed"].bool == true else { throw ClientError.integrity }
        case "storage_missing_settle": try checkMissingReceipt(data, args)
        default: break
        }
    }

    private func checkMissingReceipt(_ data: WatchValue, _ args: WatchValue) throws {
        guard data["record_id"] == args["record_id"], data["family"] == args["family"],
              data["state"].string == "settled" else { throw ClientError.integrity }
    }

    private func finish(_ request: StoragePending, data: WatchValue) async throws {
        switch request.method {
        case "backup_prune_preview", "backup_incomplete_preview":
            try await inspected(data, incomplete: request.method == "backup_incomplete_preview")
        case "restore_preview": try await verifiedRestore(request, data: data)
        case "backup_export", "export_project": try readyForExport(request, data: data)
        case "cleanup_job_cancel", "cleanup_job_retry", "project_edit", "archive_storage_settings":
            if let id = request.target.projectID, case .home = screen { screen = .project(try allowedProject(id)) }
            _ = try await display(screen)
        case "storage_missing_settle":
            if let missing {
                _ = history.popLast()
                _ = try await display(.files(missing.query))
            } else { try await resetPage() }
        default: try await resetPage()
        }
    }

    private func resetPage() async throws {
        history = []
        _ = try await display(initialScreen())
    }

    private func inspected(_ data: WatchValue, incomplete: Bool) async throws {
        health = try await storage.storageStatus()
        try await validate()
        guard let plan = BackupPlan(data, incomplete: incomplete, latestVerified: health?.verifiedBackup?.backup, scope: scope),
              data["snapshot_count"].integer == Int64(plan.rows.count),
              plan.rows.allSatisfy({ !$0.prune || ($0.digest?.isBackupDigest == true && ($0.revision ?? 0) > 0) })
        else { throw ClientError.integrity }
        self.plan = plan
        orphans = data["orphan_staging_directories"].array
        if data["has_more_orphan_staging"].bool == true {
            orphans.append(.object(["operation_id": .string("Additional unrecorded captures")]))
        }
        _ = try await go(.plan)
    }

    private func verifiedRestore(_ request: StoragePending, data: WatchValue) async throws {
        guard let id = request.args["backup_id"].display else { throw ClientError.integrity }
        let current = try await storage.read(["v1", "backups", id])
        try await validate()
        guard let digest = current["manifest_sha256"].string, current["backup_id"].string.opaqueID == id.opaqueID,
              current["status"].string == "complete", detail == .null || detail["manifest_sha256"].string == digest,
              let preview = BackupRestorePreview(data, backup: id, digest: digest) else { throw ClientError.integrity }
        if backup == nil {
            backup = BackupRow(.object(["backup_id": .string(id), "manifest_sha256": .string(digest),
                                        "state": .string("complete"), "prune": .boolean(false)]))
        }
        detail = current
        restore = preview
        _ = try await go(.restore)
    }

    private func readyForExport(_ request: StoragePending, data: WatchValue) throws {
        guard let id = request.target.projectID else { throw ClientError.stale }
        project = try allowedProject(id)
        if request.method == "backup_export" {
            guard let portable = PortableBackupExport(data, project: id) else { throw ClientError.integrity }
            export = .portable(portable)
        } else {
            guard data["project"]["id"].string.opaqueID == id.opaqueID else { throw ClientError.integrity }
            export = .project(data)
        }
        guard var group = receipt else { throw ClientError.integrity }
        group.actions = ["save_export", "back"]
        history.append((screen, 0))
        receipt = nil
        page = StoragePage("Export ready", group)
    }
}
