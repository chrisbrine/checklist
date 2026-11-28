import Foundation
import GRDB

extension CommandRouter {
    // The owner status and the automatic attempt project the same exact
    // identity as the failed agent operation.
    static let backupMissingFileFields = [
        "project_id","project_name","task_id","ticket_key","attachment_id","attachment_name","representation",
        "family","record_id","relative_path","source_capture_id","manifest_id","source_execution_id",
        "storage_job_id","historical_catalog_id",
    ]

    func managedBackupFailureContext(_ db: Database, relative: String) throws -> JSON? {
        let components = try StorageObjectFiles.parts(relative)
        guard let namespace = components.first else {return nil}
        let bindings = try ManagedPathRelocation.captureBindings(db,root:root)
        let relocation = ManagedPathRelocation.Plan(decisions:bindings.mapValues { .init(relative:$0,reason:nil) })
        let absolute = root.appendingPathComponent(relative).path
        let pathArguments: StatementArguments = [Data(relative.utf8),Data(absolute.utf8)]
        typealias Match = (record: DecodedEnvelope, file: ManagedFileRequirement)

        func match(_ row: Row, family: String? = nil) throws -> Match? {
            let record = try GRDBRecordEnvelopeAdapter.decode(row)
            var file: ManagedFileRequirement?
            try ManagedFileRequirements.visitRecord(record,db:db,root:root,relocation:relocation,family:family) { result in
                if case .success(let requirement) = result,
                   requirement.descriptor.relativePath.utf8.elementsEqual(relative.utf8),file == nil {
                    file = requirement
                }
            }
            return file.map {(record,$0)}
        }
        func first(_ clause: String, arguments: StatementArguments, family: String) throws -> Match? {
            let cursor = try Row.fetchCursor(db,sql:"SELECT " + Self.canonicalRecordColumns +
                " FROM records WHERE " + clause + " ORDER BY id COLLATE BINARY",arguments:arguments)
            while let row = try cursor.next() {
                if let found = try match(row,family:family) {return found}
            }
            return nil
        }
        let found: Match?
        switch namespace {
        case "objects":
            if relative.hasPrefix("objects/backup-catalogs/"),
               let row = try Row.fetchOne(db,sql:"""
                    SELECT key,value FROM metadata
                    WHERE key GLOB 'backup-historical-catalog:*'
                    AND CASE WHEN json_valid(value) THEN json_extract(value,'$.path') END = CAST(? AS TEXT) COLLATE BINARY
                    ORDER BY key LIMIT 1
                    """,arguments:[Data(relative.utf8)]) {
                let key: String = row["key"], raw: String = row["value"]
                let requirement = try ManagedFileRequirements.historicalCatalog(jsonObject(raw),key:key,root:root)
                return ["family":requirement.family,"record_id":requirement.recordID,
                        "relative_path":relative,"historical_catalog_id":key]
            }
            var attachment: Match?
            for row in try ManagedImportStageReferences.scanAttachmentRows(db,absolute:absolute,relative:relative) {
                if let candidate = try match(row) {attachment = candidate;break}
            }
            if let attachment {found = attachment}
            else {
                found = try first("""
                    type='storage_job' AND CASE WHEN json_valid(data) THEN
                    json_extract(data,'$.kind')='attachment_import' AND json_extract(data,'$.state')='finalized'
                    AND EXISTS (SELECT 1 FROM json_each(data,'$.objects') item
                        WHERE CASE WHEN item.type='object' THEN json_extract(item.value,'$.final') END = CAST(? AS TEXT) COLLATE BINARY)
                    ELSE 0 END
                    """,arguments:[Data(relative.utf8)],family:"finalized_attachment_import")
            }
        case "icons":
            found = try first("""
                type='project' AND CASE WHEN json_valid(data) THEN json_extract(data,'$.icon_path') END
                    COLLATE BINARY IN (CAST(? AS TEXT),CAST(? AS TEXT))
                """,arguments:pathArguments,family:"project_icon")
        case "source-captures":
            guard components.count >= 5,components[3] == "source" else {return nil}
            let captureID: StatementArguments = [Data(components[2].utf8)]
            if let canonical = try first("type='source_capture' AND id=CAST(? AS TEXT) COLLATE BINARY",
                                         arguments:captureID,family:"source_capture") {found = canonical}
            else {
                found = try first("""
                    type='manifest' AND CASE WHEN json_valid(data) THEN json_extract(data,'$.evidence.source_capture.id') END
                        = CAST(? AS TEXT) COLLATE BINARY
                    """,arguments:captureID,family:"source_capture")
            }
        case "source-executions":
            found = try first("""
                type='source_execution' AND CASE WHEN json_valid(data) THEN json_extract(data,'$.output_path') END
                    COLLATE BINARY IN (CAST(? AS TEXT),CAST(? AS TEXT))
                """,arguments:pathArguments,family:"source_execution_output")
        default: return nil
        }
        guard let (record,file) = found else {return nil}
        var details: JSON = ["family":file.family,"record_id":file.recordID,"relative_path":relative]
        if let projectID = file.projectID {
            details["project_id"] = projectID
            details["project_name"] = (try? self.record(db,projectID,type:"project"))?["name"] ?? projectID
            if let taskID = file.taskID {
                details["task_id"] = taskID
                details["ticket_key"] = (try? scoped(db,taskID,projectID,type:"task"))?["key"]
            }
        }
        switch file.family {
        case "attachment_original","attachment_preview":
            details["attachment_id"] = file.recordID
            details["attachment_name"] = record.object["name"] ?? file.recordID
            details["representation"] = file.family == "attachment_preview" ? "preview" : "original"
        case "source_capture":
            details["source_capture_id"] = file.recordID
            if record.type == "manifest" {details["manifest_id"] = record.id}
        case "source_execution_output":
            details["source_execution_id"] = file.recordID
            details["source_capture_id"] = record.object["source_capture_id"]
        case "finalized_attachment_import":
            details["storage_job_id"] = file.recordID
            details["attachment_id"] = record.object["attachment_id"]
        default: break
        }
        return details
    }

    func namedManagedBackupFailure(_ failure: StorageSnapshotFailure, context: JSON) -> CoreError {
        let report = StorageFailureReport(failure)
        report.log()
        var details = report.details.merging(context) {_,value in value}
        details["command_outcome"] = "rejected"
        let family = context["family"] as? String ?? ""
        let step: String
        if family == "attachment_original" {
            step = "Use attachment_missing_list for the affected project. Recover the original from a verified backup or record the loss with attachment_missing_settle, then run backup_create with a new command ID."
        } else {
            step = "Keep the store and existing backups. Use storage_missing_list to locate the loss. Recover the file from a verified backup or record the absence with storage_missing_settle, then run backup_create with a new command ID."
        }
        details["next_step"] = step
        let ticket = (context["ticket_key"] as? String ?? context["task_id"] as? String).map {" on ticket " + $0} ?? ""
        let project = (context["project_name"] as? String).map {" in project “" + $0 + "”"} ?? ""
        let subject: String
        if let attachment = context["attachment_name"] as? String {
            let representation = family == "attachment_preview" ? "preview" : "managed original"
            subject = "the \(representation) for “\(attachment)”"
        } else {
            subject = "the required managed file “\(context["relative_path"] as? String ?? "")”"
        }
        return CoreError("BACKUP_IO_ERROR","Backup could not find \(subject)\(ticket)\(project). " + report.explanation + " " + step,details:details)
    }
}
