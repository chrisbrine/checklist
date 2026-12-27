import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

extension StorageVisit {
    func projectPage(_ selected: StorageProject) async throws -> StoragePage {
        project = selected
        let id = try projectKey()
        try await validate(id)
        settings = try await storage.projectSettings(id)
        try await validate(id)
        var group = StorageGroup(title: "Project storage", actions: ["refresh", "check_files", "load_receipts", "load_jobs", "export_project"])
        if settings == nil { group.detail = "Project rules unavailable." }
        var page = StoragePage(selected.name, group)
        if let settings {
            try await addArchive(settings, to: &page)
            let value = settings.value["ticket_cleanup"]
            if value != .null {
                let policy = ClosedStoragePolicy(value)
                let initial = ["done": String(policy.done), "purge": String(policy.purge), "days": String(policy.days)]
                let detail = "Evidence cleanup keeps ticket history. Purging keeps only a ticket reference."
                let cleanup = StorageGroup(title: "Closed tickets", detail: detail, editor: "edit_cleanup",
                                           values: initial, actions: ["save_cleanup"])
                page.edit(try await restored(cleanup), limits: ["done": 5, "purge": 5, "days": 5])
            }
        }
        return page
    }

    private func addArchive(_ settings: ProjectStorageSnapshot, to page: inout StoragePage) async throws {
        guard let policy = ArchiveStoragePolicy.observed(settings.value["archive_storage"]) else {
            page.append(.init(title: "Archive storage", detail: "No archive rule available."))
            return
        }
        let initial = ["preset": policy.preset, "threshold": policy.threshold, "budget": policy.budget,
                       "unit": policy.unit == 1 ? "bytes" : "mib"]
        if settings.canSaveArchive {
            let group = StorageGroup(title: "Archive storage", editor: "edit_archive", values: initial, actions: ["save_archive"])
            page.edit(try await restored(group), limits: ["preset": 40, "threshold": 19, "budget": 19, "unit": 5])
        } else {
            var group = StorageGroup(title: "Archive storage", detail: "Refresh for the latest editable rule.")
            group.show(settings.value["archive_storage"], ["preset", "large_original_bytes", "retained_budget_bytes"])
            page.append(group)
        }
    }

    func validField(_ name: String, _ value: String) -> Bool {
        switch name {
        case "preset": return ["clean_large_managed_on_archive", "keep_originals"].contains(value)
        case "unit": return ["bytes", "mib"].contains(value)
        case "done", "purge": return Bool(value) != nil
        case "days", "threshold", "budget", "keep": return value.utf8.allSatisfy { (48...57).contains($0) }
        default: return false
        }
    }

    func fields(_ name: String) throws -> [String: String] {
        guard let group = page.display.groups.first(where: { $0.editor == name }) else { throw ClientError.invalidRequest }
        return group.values
    }

    func policyChange(archive: Bool) throws -> StorageChange {
        guard let settings, let project else { throw ClientError.stale }
        let value = try archive ? archiveValue() : cleanupValue()
        let field = archive ? "archive_storage" : "ticket_cleanup"
        let method = archive ? "archive_storage_settings" : "project_edit"
        let intent = try storagePolicyIntent(method, project: project.id, field: field, value: value, observed: settings)
        let lines = value.fields.keys.sorted().compactMap { key in value[key].display.map { "\(key.storageLabel): \($0)" } }
        return StorageChange(intent, "Save \(field.storageLabel) for \(project.name)?", lines.joined(separator: "\n"))
    }

    private func archiveValue() throws -> WatchValue {
        let values = try fields("edit_archive")
        var policy = ArchiveStoragePolicy()
        policy.preset = values["preset"] ?? ""
        policy.threshold = values["threshold"] ?? ""
        policy.budget = values["budget"] ?? ""
        policy.unit = values["unit"] == "bytes" ? 1 : 1_048_576
        guard let value = policy.value else { throw ClientError.invalidRequest }
        return value
    }

    private func cleanupValue() throws -> WatchValue {
        let values = try fields("edit_cleanup")
        guard let days = Int64(values["days"] ?? ""), (1...36_500).contains(days) else { throw ClientError.invalidRequest }
        var policy = ClosedStoragePolicy()
        policy.days = days
        policy.done = values["done"] == "true"
        policy.purge = values["purge"] == "true"
        return policy.value
    }
}
