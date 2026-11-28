import Foundation
import GRDB

extension CommandRouter {
    private static let backupCapacityAttentionKey = "storage-backup-capacity-attention"
    private static let backupMissingAttachmentAttentionKey = "storage-backup-missing-attachment-attention"

    func backupCapacityAttention(_ db: Database) throws -> JSON? {
        try String.fetchOne(db, sql: "SELECT value FROM metadata WHERE key=?",
                            arguments: [Self.backupCapacityAttentionKey]).map { jsonObject($0) }
    }

    func backupMissingAttachmentAttention(_ db: Database) throws -> JSON? {
        guard let raw = try String.fetchOne(db,sql:"SELECT value FROM metadata WHERE key=?",
                                            arguments:[Self.backupMissingAttachmentAttentionKey]) else {return nil}
        var attention = jsonObject(raw)
        // A pre-CL-533 failure is already an episode, identified by its attempt.
        attention["failure_id"] = attention["failure_id"] ?? attention["command_id"]
        return attention
    }

    func dismissBackupAttention(_ db: Database, params: JSON, caller: Caller) throws -> JSON {
        try owner(caller)
        let failure = try text(params,"failure_id",max:100)
        guard var attention = try backupMissingAttachmentAttention(db),
              attention["failure_id"] as? String == failure else {
            throw CoreError("BACKUP_ATTENTION_CHANGED","The backup failure has changed. Check the current failure before dismissing it.")
        }
        if attention["dismissal"] == nil {
            let dismissal: JSON = ["origin":"human_ui","actor":caller.principal,"dismissed_at":now()]
            attention["dismissal"] = dismissal
            try saveBackupAttention(db,key:Self.backupMissingAttachmentAttentionKey,item:attention)
            try event(db,caller:caller,project:attention["project_id"] as? String,
                      entity:attention["task_id"] as? String,kind:"backup_missing_attachment_attention_dismissed",
                      data:dismissal.merging(["failure_id":failure,"attachment_id":attention["attachment_id"] ?? NSNull()]) {_,value in value})
        }
        return ["failure_id":failure,"dismissal":attention["dismissal"] ?? NSNull()]
    }

    private func saveBackupAttention(_ db: Database, key: String, item: JSON) throws {
        try db.execute(sql: "INSERT OR REPLACE INTO metadata(key,value) VALUES (?,?)",
                       arguments: [key, try jsonString(item)])
    }

    func backupErrorNamingMissingAttachment(_ error: Error, stage: URL, folderAccess: StorageFolderAccess) -> CoreError? {
        guard let failure = error as? StorageSnapshotFailure,case .systemCall(let system) = failure,
              system.code == ENOENT,system.root?.utf8.elementsEqual(root.path.utf8) == true,
              let relative = system.path else {return nil}
        let context: JSON?
        do {
            // Database capture is already closed and normalized when source
            // object checks start. Attribute the loss to that exact snapshot,
            // even if the live ticket or attachment has changed since capture.
            let files = try StorageObjectFiles(root:stage,folderAccess:folderAccess)
            guard try files.regularFileExists("database.sqlite") else {return nil}
            var config = Configuration();config.readonly = true
            config.prepareDatabase {try SchemaMigrations.installStorageCollation($0)}
            let captured = try DatabaseQueue(path:stage.appendingPathComponent("database.sqlite").path,configuration:config)
            defer {try? captured.close()}
            context = try captured.read { db in try managedBackupFailureContext(db,relative:relative) }
        } catch {return nil}
        return context.map {namedManagedBackupFailure(failure,context:$0)}
    }

    /// One owner attention item for the current unresolved refusal. The backup
    /// reservation stays held until this write finishes, so a newer verified
    /// backup cannot clear the item before an older failure records it.
    func recordBackupAttention(command: String?, error: Error) {
        guard let command, let error = error as? CoreError else {return}
        let capacity = ["BACKUP_CAPACITY_EXCEEDED","BACKUP_DEADLINE_EXCEEDED"].contains(error.code)
        let missing = error.code == "BACKUP_IO_ERROR" && error.details["reason"] as? String == "file_missing" &&
            (error.details["family"] is String || error.details["attachment_id"] is String)
        guard capacity || missing else {return}
        let key = missing ? Self.backupMissingAttachmentAttentionKey : Self.backupCapacityAttentionKey
        let kind = missing ? "backup_missing_attachment_attention" : "backup_capacity_attention"
        do {
            try dbQueue.write { db in
                var item: JSON = ["command_id": command, "error_code": error.code, "failed_at": now()]
                let fields = missing ? Self.backupMissingFileFields : ["measured_bytes","measured_objects","required_free_bytes","available_bytes"]
                for field in ["reason","next_step"] + fields {
                    item[field] = error.details[field]
                }
                if missing {
                    if let prior = try backupMissingAttachmentAttention(db),
                       sameMissingFileEpisode(prior,item) {
                        item["failure_id"] = prior["failure_id"]
                        item["dismissal"] = prior["dismissal"]
                    } else {
                        item["failure_id"] = command
                    }
                }
                let replacedKey = missing ? Self.backupCapacityAttentionKey : Self.backupMissingAttachmentAttentionKey
                try db.execute(sql:"DELETE FROM metadata WHERE key=?",arguments:[replacedKey])
                try saveBackupAttention(db,key:key,item:item)
                let caller = Caller(role: "owner", installation: Self.doneEvidenceBackupInstallation, projectIDs: [])
                try event(db,caller:caller,project:nil,entity:nil,kind:kind,data:["error_code":error.code])
            }
        } catch {
            fputs("Backup attention could not be recorded. The backup failure remains in its command result.\n",stderr)
        }
    }

    private func sameMissingFileEpisode(_ prior: JSON, _ item: JSON) -> Bool {
        let failureScope = ["error_code","reason","project_id"]
        guard failureScope.allSatisfy({(prior[$0] as? String) == (item[$0] as? String)}) else {return false}
        if let family = prior["family"] as? String, let record = prior["record_id"] as? String,
           let path = prior["relative_path"] as? String {
            return family == item["family"] as? String && record == item["record_id"] as? String &&
                (item["relative_path"] as? String)?.utf8.elementsEqual(path.utf8) == true
        }
        // Pre-census episodes only identify an attachment and its representation.
        guard let attachment = prior["attachment_id"] as? String,
              let representation = prior["representation"] as? String else {return false}
        return attachment == item["attachment_id"] as? String && representation == item["representation"] as? String
    }

    func clearBackupAttention(_ db: Database) throws {
        try db.execute(sql:"DELETE FROM metadata WHERE key IN (?,?)",
                       arguments:[Self.backupCapacityAttentionKey,Self.backupMissingAttachmentAttentionKey])
    }
}
