import Foundation
import GRDB

struct ManagedFileRequirement {
    let descriptor: StorageSnapshotObject
    let authority: String
    let family: String
    let recordID: String
    let authorityRecordID: String?
    let projectID: String?
    let taskID: String?
    let revision: Int?
    let alreadySettled: Bool
    var intentionallyCleaned: Bool
    let lastKnownSHA256: String?
    let lastKnownSize: Int64?

    init(descriptor: StorageSnapshotObject, authority: String, family: String, recordID: String,
         projectID: String?, taskID: String?, revision: Int?, authorityRecordID: String? = nil,
         alreadySettled: Bool = false, intentionallyCleaned: Bool = false, lastKnownSHA256: String? = nil, lastKnownSize: Int64? = nil) {
        self.descriptor = descriptor
        self.authority = authority
        self.family = family
        self.recordID = recordID
        self.authorityRecordID = authorityRecordID
        self.projectID = projectID
        self.taskID = taskID
        self.revision = revision
        self.alreadySettled = alreadySettled
        self.intentionallyCleaned = intentionallyCleaned
        self.lastKnownSHA256 = lastKnownSHA256 ?? descriptor.expectedSHA256
        self.lastKnownSize = lastKnownSize ?? descriptor.expectedSize ?? descriptor.linkTarget.map {Int64($0.utf8.count)}
    }
}

struct ManagedUncheckableRequirement: Error {
    let family: String
    let recordID: String
    let projectID: String?
    let taskID: String?
    let relativePath: String?
    let revision: Int?
}

/// Read-only projection of the canonical records that require managed bytes.
/// Recovery-only objects retained opportunistically in backups have no mandatory path.
enum ManagedFileRequirements {
    static let families = [
        "attachment_original", "attachment_preview", "project_icon", "source_capture",
        "source_execution_output", "finalized_attachment_import", "historical_backup_catalog"
    ]

    private static let recordFamilies = [
        "attachment": ["attachment_original", "attachment_preview"],
        "project": ["project_icon"],
        "source_capture": ["source_capture"],
        "manifest": ["source_capture"],
        "source_execution": ["source_execution_output"],
        "storage_job": ["finalized_attachment_import"]
    ]

    static func visit(_ db: Database, root: URL, projectID: String, family: String? = nil,
                      recordID: String? = nil, includeGlobal: Bool = false, authorityRecordID: String? = nil,
                      relativePath: String? = nil,
                      _ visit: (Result<ManagedFileRequirement, ManagedUncheckableRequirement>) throws -> Void) throws {
        let budget = StorageSnapshotBudget.production()
        let targetedCapture = family == "source_capture" ? recordID : nil
        let scopedTypes = recordFamilies.keys.filter { type in
            if targetedCapture != nil && authorityRecordID == nil && type == "manifest" {return false}
            return family.map { recordFamilies[type]?.contains($0) == true } ?? true
        }
        if !scopedTypes.isEmpty {
            let relocation: ManagedPathRelocation.Plan
            if family == nil || family == "source_capture" {
                // Use recorded bindings only. A legacy relocation inference hashes
                // file contents, which the census has no authority to read.
                let bindings = try ManagedPathRelocation.captureBindings(db,root:root,budget:budget)
                relocation = .init(decisions:bindings.mapValues { .init(relative:$0,reason:nil) })
            } else {
                relocation = .init(decisions:[:])
            }
            // A targeted settlement must not scan all projects or their cleanup history
            // while it holds the writer. Census reads the scoped history on a read connection.
            let cleanup = recordID == nil && (family == nil || family == "source_capture" || family == "attachment_preview")
                ? try ManagedFileLoss.doneEvidenceOmissions(db,projectID:projectID,check:budget.check) : [:]
            var query = "SELECT " + CommandRouter.canonicalRecordColumns + ", " + StorageSnapshotWorkingBytes.envelopeLength +
                " FROM records WHERE project_id=CAST(? AS TEXT) AND type IN (" +
                scopedTypes.sorted().map { "'\($0)'" }.joined(separator:",") + ")"
            var arguments: [DatabaseValueConvertible] = [Data(projectID.utf8)]
            if scopedTypes.contains("storage_job") {
                query += """
                     AND (type<>'storage_job' OR CASE WHEN json_valid(data)
                          THEN json_extract(data,'$.kind')='attachment_import'
                            AND json_extract(data,'$.state')='finalized'
                            AND json_type(data,'$.attachment_owner_id') IS NOT 'text'
                          ELSE 1 END)
                    """
            }
            if let targetedCapture, let authorityRecordID {
                // The census identifies an exact manifest for nested-only files.
                // Check it and any canonical record by primary key, without scanning
                // a project's large manifest payloads under the writer reservation.
                query += """
                     AND id IN (CAST(? AS TEXT),CAST(? AS TEXT))
                     AND ((type='source_capture' AND id=CAST(? AS TEXT))
                       OR (type='manifest' AND id=CAST(? AS TEXT)))
                    """
                let capture = Data(targetedCapture.utf8), manifest = Data(authorityRecordID.utf8)
                arguments += [capture,manifest,capture,manifest]
            } else if let recordID {
                query += " AND id=CAST(? AS TEXT)"
                arguments.append(Data(recordID.utf8))
            }
            // A direct capture comes before manifest copies of the same capture.
            query += " ORDER BY CASE type WHEN 'source_capture' THEN 0 WHEN 'manifest' THEN 1 ELSE 2 END,id COLLATE BINARY"
            let rows = try Row.fetchCursor(db,sql:query,arguments:StatementArguments(arguments))
            let working = StorageSnapshotWorkingBytes(budget)
            while let row = try rows.next() {
                try autoreleasepool {
                    try budget.check()
                    let record: DecodedEnvelope
                    do {
                        try working.requireEnvelope(row)
                        record = try GRDBRecordEnvelopeAdapter.decode(row)
                    } catch {
                        let id = (row["id"] as String?) ?? "unavailable-record-id"
                        let type: String = row["type"]
                        for name in recordFamilies[type] ?? [] where family == nil || family == name {
                            try visit(.failure(.init(family:name,recordID:id,projectID:projectID,
                                                     taskID:nil,relativePath:nil,revision:nil)))
                        }
                        return
                    }
                    try visitRecord(record,db:db,root:root,relocation:relocation,family:family,
                                    loadPreviewProof:recordID != nil,expectedCaptureID:targetedCapture,
                                    relativePath:relativePath,check:budget.check) { result in
                        if let relativePath {
                            switch result {
                            case .success(let value):
                                guard value.descriptor.relativePath.utf8.elementsEqual(relativePath.utf8) else {return}
                            case .failure(let invalid):
                                if let path = invalid.relativePath, !path.utf8.elementsEqual(relativePath.utf8) {return}
                            }
                        }
                        if case .success(var requirement) = result,
                           ["source_capture","attachment_preview"].contains(requirement.family),
                           cleanup[Data(requirement.descriptor.relativePath.utf8)]?.contains(where: {
                               $0.matches(requirement.descriptor)
                           }) == true {
                            requirement.intentionallyCleaned = true
                            try visit(.success(requirement))
                        } else {try visit(result)}
                    }
                }
            }
        }
        if includeGlobal, family == nil || family == "historical_backup_catalog" {
            var query = "SELECT key,value AS catalog,length(CAST(value AS BLOB)) AS snapshot_envelope_bytes" +
                " FROM metadata WHERE key GLOB 'backup-historical-catalog:*'"
            var arguments = StatementArguments()
            if let recordID {
                query += " AND key=CAST(? AS TEXT) COLLATE BINARY"
                arguments = StatementArguments([Data(recordID.utf8)])
            }
            let rows = try Row.fetchCursor(db,sql:query,arguments:arguments)
            let working = StorageSnapshotWorkingBytes(budget)
            while let row = try rows.next() {
                try budget.check()
                let key: String = row["key"]
                let result: Result<ManagedFileRequirement, ManagedUncheckableRequirement>
                do {
                    try working.requireEnvelope(row)
                    let catalog = try historicalCatalog(jsonObject(row["catalog"] as String),key:key,root:root)
                    if let relativePath, !catalog.descriptor.relativePath.utf8.elementsEqual(relativePath.utf8) {continue}
                    result = .success(catalog)
                } catch {
                    result = .failure(.init(family:"historical_backup_catalog",recordID:key,projectID:nil,
                                            taskID:nil,relativePath:nil,revision:nil))
                }
                try visit(result)
            }
        }
    }

    static func visitRecord(_ record: DecodedEnvelope, db: Database, root: URL,
                            relocation: ManagedPathRelocation.Plan, family: String? = nil,
                            loadPreviewProof: Bool = false, expectedCaptureID: String? = nil,
                            relativePath: String? = nil, check: () throws -> Void = {},
                            _ visit: (Result<ManagedFileRequirement, ManagedUncheckableRequirement>) throws -> Void) throws {
        let value = record.object
        let revision = Int(exactly:record.revision)
        let owner = record.projectID
        let task = value["task_id"] as? String
        let prefix = record.type + ":" + record.id

        func wanted(_ name: String) -> Bool {family == nil || family == name}

        func checked(_ name: String, stored: Any?, namespace: String,
                     make: (String) throws -> ManagedFileRequirement) throws {
            guard wanted(name) else {return}
            var relativePath: String?
            let result: Result<ManagedFileRequirement, ManagedUncheckableRequirement>
            do {
                let path = try localPath(stored,namespace:namespace,root:root,relocation:relocation)
                relativePath = path
                result = .success(try make(path))
            } catch {
                result = .failure(.init(family:name,recordID:record.id,projectID:owner,taskID:task,
                                        relativePath:relativePath,revision:revision))
            }
            try visit(result)
        }

        func regular(_ relative: String, _ authority: String, _ name: String, sha: String? = nil,
                     size: Int64? = nil, alreadySettled: Bool = false,
                     proof: (sha: String, size: Int64)? = nil) -> ManagedFileRequirement {
            let object = StorageSnapshotObject(relativePath:relative,kind:"file",expectedSHA256:sha,
                                               expectedSize:size,executable:false,linkTarget:nil,authorities:[authority])
            return .init(descriptor:object,authority:authority,family:name,recordID:record.id,
                         projectID:owner,taskID:task,revision:revision,alreadySettled:alreadySettled,
                         lastKnownSHA256:proof?.sha,lastKnownSize:proof?.size)
        }

        switch record.type {
        case "attachment":
            guard value["mode"] as? String == "managed" else {
                if value["mode"] as? String != "external_reference" {
                    for name in ["attachment_original","attachment_preview"] where wanted(name) {
                        try visit(.failure(.init(family:name,recordID:record.id,projectID:owner,
                                                 taskID:task,relativePath:nil,revision:revision)))
                    }
                }
                return
            }
            let availability = value["availability"] as? String
            if !["original_cleaned",CommandRouter.originalCleanupPending].contains(availability ?? "") {
                // A portable historical loss can carry no current pathname at all.
                // Its attachment receipt still exists, but it is outside this file census.
                if value["path"] != nil || (try? AttachmentOriginalLoss.recorded(in:value)) == nil {
                    try checked("attachment_original",stored:value["path"],namespace:"objects") { relative in
                        guard ["available","original_missing","unavailable","damaged"].contains(availability ?? "") else {
                            throw StorageSnapshotFailure.unsupportedAuthority
                        }
                        return regular(relative,prefix + ":original","attachment_original",
                                       sha:try digest(value["sha256"]),size:try length(value["size"]),
                                       alreadySettled:try AttachmentOriginalLoss.recorded(in:value) != nil)
                    }
                }
            }
            if let preview = value["preview_path"] {
                try checked("attachment_preview",stored:preview,namespace:"objects") { relative in
                    let proof = loadPreviewProof ? try previewProof(db,record:record,path:relative,root:root) : nil
                    return regular(relative,prefix + ":preview","attachment_preview",proof:proof)
                }
            }

        case "project":
            if value["icon_asset"] != nil || value["icon_path"] != nil {
                try checked("project_icon",stored:value["icon_path"],namespace:"icons") { relative in
                    guard let asset = value["icon_asset"] as? JSON, let id = asset["id"] as? String, !id.isEmpty else {
                        throw StorageSnapshotFailure.unsupportedAuthority
                    }
                    return regular(relative,prefix + ":icon","project_icon",sha:try digest(asset["sha256"]))
                }
            }

        case "source_capture", "manifest":
            guard wanted("source_capture") else {return}
            let nested = record.type == "manifest"
            let capture: JSON
            if nested {
                guard let raw = value["evidence"] else {return}
                guard let evidence = raw as? JSON else {
                    try visit(.failure(.init(family:"source_capture",recordID:record.id,projectID:owner,
                                             taskID:task,relativePath:nil,revision:nil)))
                    return
                }
                guard let rawCapture = evidence["source_capture"] else {return}
                guard let source = rawCapture as? JSON else {
                    try visit(.failure(.init(family:"source_capture",recordID:record.id,projectID:owner,
                                             taskID:task,relativePath:nil,revision:nil)))
                    return
                }
                capture = source
            } else {
                capture = value
            }
            let captureID = capture["id"] as? String ?? record.id
            if let expectedCaptureID, !captureID.utf8.elementsEqual(expectedCaptureID.utf8) {return}
            let captureTask = task ?? capture["task_id"] as? String
            let captureRevision = nested ? nil : revision
            let entries: [StorageSnapshotObject]
            do {
                guard let owner, let captureOwner = capture["project_id"] as? String,
                      owner.utf8.elementsEqual(captureOwner.utf8) else {
                    throw StorageSnapshotFailure.unsupportedAuthority
                }
                let path = try localPath(capture["snapshot_path"],namespace:"source-captures",root:root,relocation:relocation)
                entries = try StorageSnapshotAuthority.captureEntries(capture,relativeRoot:path,attribution:prefix,
                                                                       onlyRelativePath:relativePath,check:check).objects
                if let relativePath {
                    if entries.first?.kind == "symlink" {
                        let inventory = try StorageSnapshotAuthority.captureEntries(capture,relativeRoot:path,
                                                                                  attribution:prefix,check:check)
                        let graph = Dictionary(uniqueKeysWithValues:inventory.objects.map {($0.relativePath,$0)})
                        _ = try StorageSnapshotAuthority.capturedLinkClosure(relativePath,entries:graph)
                    }
                } else {try StorageSnapshotAuthority.validateCapturedLinks(entries)}
            } catch {
                try check()
                try visit(.failure(.init(family:"source_capture",recordID:captureID,projectID:owner,
                                         taskID:captureTask,relativePath:nil,revision:captureRevision)))
                return
            }
            for descriptor in entries {
                try check()
                try visit(.success(.init(descriptor:descriptor,authority:"source_capture:" + captureID,
                                         family:"source_capture",recordID:captureID,projectID:owner,
                                         taskID:captureTask,revision:captureRevision,authorityRecordID:nested ? record.id : nil)))
            }

        case "source_execution":
            if let output = value["output_path"] {
                try checked("source_execution_output",stored:output,namespace:"source-executions") { relative in
                    guard ["passed","failed","stale","completed","canceled","stopped"].contains(value["state"] as? String ?? ""),
                          value["process_stop_unverified"] as? Bool != true else {
                        throw StorageSnapshotFailure.unsupportedAuthority
                    }
                    return regular(relative,prefix + ":output","source_execution_output",sha:try digest(value["output_sha256"]))
                }
            }

        case "storage_job":
            guard wanted("finalized_attachment_import"), value["kind"] as? String == "attachment_import",
                  value["state"] as? String == "finalized", !(value["attachment_owner_id"] is String) else {return}
            let originals = (value["objects"] as? [JSON] ?? []).filter {$0["representation"] as? String == "original"}
            if originals.isEmpty {
                try visit(.failure(.init(family:"finalized_attachment_import",recordID:record.id,projectID:owner,
                                         taskID:task,relativePath:nil,revision:revision)))
            }
            for original in originals {
                try checked("finalized_attachment_import",stored:original["final"],namespace:"objects") { relative in
                    regular(relative,prefix + ":final:original","finalized_attachment_import",
                            sha:try digest(original["sha256"]),size:try length(original["size"]))
                }
            }

        default: break
        }
    }

    static func historicalCatalog(_ value: JSON,key: String,root: URL) throws -> ManagedFileRequirement {
        guard key.hasPrefix("backup-historical-catalog:"), let path = value["path"] as? String, path.hasPrefix("objects/backup-catalogs/"),
              try ManagedPaths.relative(path,family:"objects/backup-catalogs",root:root) == path else {
            throw StorageSnapshotFailure.unsupportedAuthority
        }
        let authority = "metadata:" + key + ":historical_catalog"
        let object = StorageSnapshotObject(relativePath:path,kind:"file",expectedSHA256:try digest(value["sha256"]),
                                           expectedSize:try length(value["size"]),executable:false,linkTarget:nil,authorities:[authority])
        return .init(descriptor:object,authority:authority,family:"historical_backup_catalog",recordID:key,
                     projectID:nil,taskID:nil,revision:nil)
    }

    private static func localPath(_ raw: Any?, namespace: String, root: URL,
                                  relocation: ManagedPathRelocation.Plan) throws -> String {
        guard let stored = raw as? String, !stored.isEmpty,
              let path = try relocation.decision(stored,family:namespace,root:root).relative,
              try ManagedPaths.relative(path,family:namespace,root:root) == path else {
            throw StorageSnapshotFailure.unsupportedAuthority
        }
        return path
    }

    private static func digest(_ raw: Any?) throws -> String {
        guard let sha = raw as? String, ManagedFileLoss.validDigest(sha) else {
            throw StorageSnapshotFailure.unsupportedAuthority
        }
        return sha
    }

    private static func length(_ raw: Any?) throws -> Int64 {
        guard let size = try? ArchiveCleanupJob.integer(raw), size >= 0 else {
            throw StorageSnapshotFailure.unsupportedAuthority
        }
        return size
    }

    private static func previewProof(_ db: Database, record: DecodedEnvelope, path: String,
                                     root: URL) throws -> (sha: String, size: Int64)? {
        let value = record.object, history = value["media_capture_history"] as? JSON
        guard let owner = record.projectID, let jobID = value["storage_job_id"] as? String ?? history?["import_job_id"] as? String,
              let row = try Row.fetchOne(db,sql:"SELECT " + CommandRouter.canonicalRecordColumns +
                  " FROM records WHERE id=CAST(? AS TEXT) AND project_id=CAST(? AS TEXT) AND type='storage_job'",
                  arguments:[Data(jobID.utf8),Data(owner.utf8)]),
              let job = try? GRDBRecordEnvelopeAdapter.decode(row,expectedType:"storage_job").object,
              job["kind"] as? String == "attachment_import",
              let attachmentID = job["attachment_id"] as? String, attachmentID.utf8.elementsEqual(record.id.utf8),
              let entries = job["objects"] as? [JSON] else {return nil}
        let proofs = entries.compactMap { entry -> (sha: String, size: Int64)? in
            guard entry["representation"] as? String == "preview", let stored = entry["final"] as? String,
                  let relative = try? ManagedPaths.relative(stored,family:"objects",root:root), relative.utf8.elementsEqual(path.utf8),
                  let sha = try? digest(entry["sha256"]), let size = try? length(entry["size"]) else {return nil}
            return (sha,size)
        }
        return proofs.count == 1 ? proofs[0] : nil
    }
}
