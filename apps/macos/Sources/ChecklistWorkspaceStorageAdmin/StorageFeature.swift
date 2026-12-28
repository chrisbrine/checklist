import ChecklistPreferences
import ChecklistTransport
import Foundation

extension StoragePending {
    // A project can be the access context for installation data. Only
    // operations offered from a project tab belong to that tab's recovery.
    var availableInProject: Bool {
        switch method {
        case "storage_missing_settle": args["family"].string != "historical_backup_catalog"
        case "project_edit", "archive_storage_settings", "cleanup_job_cancel",
             "cleanup_job_retry", "task_archive", "export_project": true
        default: false
        }
    }

    // Recreate the same Storage feature digest as the native owner client.
    // Other areas also journal project_edit, task_archive and backup commands.
    func expectedFeature() throws -> CommandFeature? {
        guard matchesScope, Self.recognizes(method, form: target.form),
              let key = expectedForm(), target.form.opaqueID == key.opaqueID else { return nil }
        if method == "backup_export" {
            guard let id = args["backup_id"].string, let project = target.projectID else { return nil }
            return try StorageIntent(backup: id, project: project, fields: args.fields).feature()
        }
        let suffix = key == method ? nil : String(key.dropFirst(method.count + 1))
        return try StorageIntent(method, project: target.projectID, key: suffix, fields: args.fields).feature()
    }

    private func expectedForm() -> String? {
        if target.projectID != nil { return projectForm() }
        switch method {
        case "backup_pin", "restore_preview", "restore_create":
            return keyed("backup_id")
        case "backup_attention_dismiss": return keyed("failure_id")
        case "backup_create", "backup_prune", "backup_incomplete_retire", "backup_prune_preview",
             "backup_incomplete_preview", "backup_retention_set": return method
        default: return nil
        }
    }

    private func projectForm() -> String? {
        switch method {
        case "backup_export": return keyed("backup_id")
        case "export_project": return method
        case "storage_missing_settle":
            guard let family = args["family"].string, let id = args["record_id"].string else { return nil }
            return method + ":" + family + ":" + id
        case "project_edit": return args["ticket_cleanup"] == .null ? nil : "project_edit:ticket_cleanup"
        case "archive_storage_settings": return "archive_storage_settings:archive_storage"
        case "task_archive": return keyed("task_id")
        case "cleanup_job_cancel", "cleanup_job_retry": return keyed("cleanup_job_id")
        default: return nil
        }
    }

    private func keyed(_ field: String) -> String? {
        guard let id = args[field].string, !id.isEmpty else { return nil }
        return method + ":" + id
    }
}
