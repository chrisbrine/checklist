import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

struct StoragePending {
    let id: String
    let target: DraftScope
    let method: String
    let args: WatchValue
    let original: StorageChange?
    var retryable = false

    init(id: String, target: DraftScope, method: String, arguments: Data, original: StorageChange?) throws {
        self.id = id
        self.target = target
        self.method = method
        self.args = try JSONDecoder().decode(WatchValue.self, from: arguments)
        self.original = original
    }

    static func recognizes(_ method: String, form: String) -> Bool {
        switch method {
        case "backup_create", "backup_prune", "backup_incomplete_retire", "backup_prune_preview",
             "backup_incomplete_preview", "backup_retention_set", "export_project": return method == form
        case "project_edit": return form == "project_edit:ticket_cleanup"
        case "archive_storage_settings": return form == "archive_storage_settings:archive_storage"
        case "backup_pin", "backup_attention_dismiss", "backup_export", "storage_missing_settle",
             "restore_create", "restore_preview", "cleanup_job_cancel", "cleanup_job_retry", "task_archive":
            return form.hasPrefix(method + ":")
        default: return false
        }
    }

    var matchesScope: Bool {
        guard args["project_id"].string.opaqueID == target.projectID.opaqueID else { return false }
        guard method == "task_archive" else { return true }
        guard let task = args["task_id"].string, target.form.opaqueID == ("task_archive:" + task).opaqueID else { return false }
        return args["action"].string == "unarchive" && args["undo"].bool == true
    }
}

extension StorageVisit {
    func resumePending() async throws -> StoragePending? {
        for id in try await client.pendingCommandIDs(includeSettledFeatures: true) {
            try requireAccess()
            guard let entry = try? await client.pendingFeature(for: id),
                  StoragePending.recognizes(entry.method, form: entry.scope.form) else { continue }
            let pending = try StoragePending(id: id, target: entry.scope, method: entry.method, arguments: entry.arguments, original: nil)
            guard try await owns(pending) else { continue }
            if let key = entry.scope.projectID { project = try allowedProject(key) }
            try await validate(entry.scope.projectID)
            return pending
        }
        return nil
    }

    func journal(for scope: DraftScope) -> AdminJournal<Data> {
        AdminJournal(bytes: client, scope: scope)
    }

    func owns(_ request: StoragePending) async throws -> Bool {
        guard includes(request), let expected = try request.expectedFeature(),
              let actual = try await journal(for: request.target).pending() else { return false }
        return actual.id.opaqueID == request.id.opaqueID && actual.state == expected.content
    }

    private func includes(_ request: StoragePending) -> Bool {
        let projectID = request.target.projectID
        if let fixed = owner?.projectID {
            return request.availableInProject && projectID.opaqueID == fixed.opaqueID
        }
        guard let projectID else { return true }
        return projects.contains { $0.id.opaqueID == projectID.opaqueID }
    }

    // A different window can finish a command while this visit is suspended.
    // Never adopt its replacement, repeat the change or display the old receipt.
    func leaveObsoleteWait() async throws -> AdminSnapshot? {
        guard let pending, try await owns(pending) == false else { return nil }
        try await validate(pending.target.projectID)
        self.pending = nil
        receipt = nil
        _ = try await refresh()
        return try page.snapshot(.stale, "The operation changed in another window. Review the current settings.")
    }

    func waiting(_ message: String = "Check progress to see the latest result.") throws -> AdminSnapshot {
        guard let pending else { throw ClientError.stale }
        let actions = pending.retryable ? ["check_operation", "retry_original"] : ["check_operation"]
        var group = StorageGroup(title: "Operation in progress", detail: pending.method.storageLabel, actions: actions)
        group.add("Operation", receipt?.facts.first(where: { $0.label == "Operation" })?.value)
        page = StoragePage("Storage and backups", group)
        return try page.snapshot(.pending, message)
    }

    func confirm(_ change: StorageChange) async throws -> AdminSnapshot {
        let intent = change.target.intent
        try await validate(intent.target.projectID)
        guard dialogs.confirm(change) else { return try page.snapshot(.cancelled, "Cancelled. No change sent.") }
        try await validate(intent.target.projectID)
        let expected = try change.target.feature()
        let entryJournal = journal(for: intent.target)
        if let prior = try await entryJournal.pending() {
            let retained = try StoragePending(id: prior.id, target: intent.target, method: intent.method,
                                              arguments: prior.arguments, original: nil)
            guard try await owns(retained) else { throw ClientError.stale }
            pending = retained
            return try await reconcile()
        }
        try await markSubmitted(expected)
        try await validate(intent.target.projectID)
        return try await send(change, retryID: nil)
    }

    private func pendingRecord(_ change: StorageChange, id: String) throws -> StoragePending {
        let intent = change.target.intent
        return try StoragePending(id: id, target: intent.target, method: intent.method, arguments: intent.arguments, original: change)
    }

    private func send(_ change: StorageChange, retryID: String?) async throws -> AdminSnapshot {
        let intent = change.target.intent
        let result: CommandReceipt
        do {
            if let retryID {
                result = try await client.retryOwnerCommand(retryID, matching: intent) { [self] in try await verify(change) }
            } else {
                result = try await client.sendOwnerCommand(intent, feature: change.target.feature()) { [self] in try await verify(change) }
            }
        } catch ClientError.outcomeUnknown(let id) {
            try await validate(intent.target.projectID)
            guard let saved = try await journal(for: intent.target).pending(), saved.id == id,
                  saved.state == (try change.target.feature()).content else { throw ClientError.stale }
            pending = try pendingRecord(change, id: id)
            return try waiting("Reply lost. Check the original operation before trying again.")
        }
        pending = try pendingRecord(change, id: result.id)
        return try await record(StorageResult(result))
    }

    func reconcile() async throws -> AdminSnapshot {
        guard let pending else { throw ClientError.stale }
        try await validate(pending.target.projectID)
        if let current = try await leaveObsoleteWait() { return current }
        let afterRestart = pending.original == nil
        let result = try await journal(for: pending.target).recoverReceipt(pending.id, retiringAbsence: afterRestart)
        try await validate(pending.target.projectID)
        if let result { return try await record(StorageResult(result)) }
        if afterRestart {
            try await validate(pending.target.projectID)
            self.pending = nil
            receipt = nil
            _ = try await refresh()
            return try page.snapshot(.stale, "The server has no record of this operation. Review before trying again.")
        }
        if let current = try await leaveObsoleteWait() { return current }
        self.pending?.retryable = true
        return try waiting("No receipt found. You can retry the original change.")
    }

    func retry() async throws -> AdminSnapshot {
        guard let pending, pending.retryable, let original = pending.original else { throw ClientError.stale }
        if let current = try await leaveObsoleteWait() { return current }
        guard dialogs.confirm(original) else { return try waiting("Retry cancelled.") }
        try await validate(pending.target.projectID)
        return try await send(original, retryID: pending.id)
    }
}
