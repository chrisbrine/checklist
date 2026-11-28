import Foundation
import GRDB

struct StorageSnapshotObject: Codable, Equatable {
    let relativePath: String
    let kind: String
    let expectedSHA256: String?
    let expectedSize: Int64?
    let executable: Bool
    let linkTarget: String?
    var authorities: [String]
}
struct StorageSnapshotAbsence: Codable, Equatable {
    let authority: String
    let reason: String
}
struct StorageSnapshotInventory {
    var objects: [StorageSnapshotObject]
    var unavailable: [StorageSnapshotAbsence]
    var externalReferences: [String]
}

enum StorageSnapshotAuthority {
    /// Resolve only captured descriptors, never filesystem links. Every hop
    /// stays within its own capture and terminates at a canonical file descriptor.
    static func validateCapturedLinks(_ objects: [StorageSnapshotObject]) throws {
        var entries: [String:StorageSnapshotObject] = [:]
        for object in objects {
            guard entries.updateValue(object,forKey:object.relativePath) == nil else {
                throw StorageSnapshotFailure.unsupportedAuthority
            }
        }
        for link in objects where link.kind == "symlink" {
            _ = try capturedLinkClosure(link.relativePath,entries:entries)
        }
    }

    /// Shared by snapshot validation and deletion. Include every captured hop
    /// and the final file without following live filesystem links.
    static func capturedLinkClosure(_ initialPath: String,entries: [String:StorageSnapshotObject]) throws -> [String] {
        let initial = try StorageObjectFiles.parts(initialPath)
        guard initial.count >= 5, initial[0] == "source-captures", initial[3] == "source" else { throw StorageSnapshotFailure.unsupportedAuthority }
        let capturePrefix = Array(initial.prefix(4))
        var path = initialPath, visited: Set<String> = [], hops = 0, closure: [String] = []
        while true {
            guard visited.insert(path).inserted, let entry = entries[path] else { throw StorageSnapshotFailure.unsupportedAuthority }
            closure.append(path)
            if entry.kind == "file" { return closure }
            guard entry.kind == "symlink", hops < 32, let target = entry.linkTarget,
                  !target.isEmpty, !target.hasPrefix("/"), !target.contains("\0"),
                  StorageObjectFiles.sha(Data(target.utf8)) == entry.expectedSHA256 else { throw StorageSnapshotFailure.unsupportedAuthority }
            var components = try StorageObjectFiles.parts(path); components.removeLast()
            for component in target.split(separator: "/") {
                if component == "." { continue }
                if component == ".." {
                    guard components.count > capturePrefix.count else { throw StorageSnapshotFailure.unsupportedAuthority }
                    components.removeLast()
                } else { components.append(String(component)) }
            }
            guard components.count > capturePrefix.count, Array(components.prefix(4)) == capturePrefix else { throw StorageSnapshotFailure.unsupportedAuthority }
            path = components.joined(separator: "/"); hops += 1
        }
    }

    /// Canonical and embedded capture records describe the same immutable tree.
    static func captureEntries(_ value: JSON, relativeRoot: String?, attribution: String,
                               onlyRelativePath: String? = nil, check: () throws -> Void = {}) throws -> (objects:[StorageSnapshotObject], deleted:[String]) {
        func text(_ record: JSON, _ field: String) throws -> String {
            guard let value = record[field] as? String, !value.isEmpty else {throw StorageSnapshotFailure.unsupportedAuthority}
            return value
        }
        let id = try text(value,"id"), project = try text(value,"project_id")
        let path = try text(value,"snapshot_path")
        let pathParts = try StorageObjectFiles.parts(path,absolute:path.hasPrefix("/"))
        guard let familyIndex = pathParts.lastIndex(of:"source-captures") else {throw StorageSnapshotFailure.unsupportedAuthority}
        let family = relativeRoot ?? pathParts[familyIndex...].joined(separator:"/")
        let legacy = "source-captures/" + project + "/" + id + "/source"
        let current = "source-captures/project-" + hash(Data(project.utf8)) + "/" + id + "/source"
        guard family.utf8.elementsEqual(legacy.utf8) || family.utf8.elementsEqual(current.utf8),
              let files = value["files"] as? [JSON] else {throw StorageSnapshotFailure.unsupportedAuthority}
        var paths: Set<String> = [], captured: [StorageSnapshotObject] = [], deleted: [String] = []
        for file in files {
            try check()
            let name = try text(file,"path"), source = family + "/" + name
            if let onlyRelativePath, !source.utf8.elementsEqual(onlyRelativePath.utf8) {continue}
            _ = try StorageObjectFiles.parts(name)
            guard paths.insert(name).inserted else {throw StorageSnapshotFailure.unsupportedAuthority}
            let kind = try text(file,"kind"), authority = attribution + ":" + id + ":" + name
            if kind == "deleted" {deleted.append(authority);continue}
            guard let digest = file["sha256"] as? String, ManagedFileLoss.validDigest(digest) else {
                throw StorageSnapshotFailure.unsupportedAuthority
            }
            switch kind {
            case "file":
                guard let size = (file["size"] as? NSNumber)?.int64Value, size >= 0 else {throw StorageSnapshotFailure.unsupportedAuthority}
                captured.append(.init(relativePath:source,kind:kind,expectedSHA256:digest,expectedSize:size,
                    executable:file["executable"] as? Bool == true,linkTarget:nil,authorities:[authority]))
            case "symlink":
                let target = try text(file,"target")
                guard !target.hasPrefix("/"), !target.contains("\0"), StorageObjectFiles.sha(Data(target.utf8)) == digest else {
                    throw StorageSnapshotFailure.unsupportedAuthority
                }
                captured.append(.init(relativePath:source,kind:kind,expectedSHA256:digest,expectedSize:nil,
                    executable:false,linkTarget:target,authorities:[authority]))
            default: throw StorageSnapshotFailure.unsupportedAuthority
            }
        }
        return (captured,deleted)
    }

    // Closed current authority catalog, not a permission grant from a path.
    static let knownTypes = Set(EnvelopeFamily.catalog.keys)

    static func inventory(_ db: Database, root: URL, budget: StorageSnapshotBudget, objectRoot: URL? = nil,
                          permitLegacyUnknownAbsence: Bool = false, checkUnsettledOriginal: ((String) throws -> Bool)? = nil,
                          checkManagedLoss: ((StorageSnapshotObject) throws -> Bool)? = nil,
                          retainedExists: (String) throws -> Bool) throws -> StorageSnapshotInventory {
        var objects: [String: StorageSnapshotObject] = [:]
        var attributions: [String: Set<String>] = [:]
        var omittedCaptureDescriptors: [Data:StorageSnapshotObject] = [:]
        var unavailable: [StorageSnapshotAbsence] = [], external: [String] = []
        let relocation = try ManagedPathRelocation.snapshotPlan(db, root: root, budget: budget, objectRoot: objectRoot)
        var working = StorageSnapshotWorkingBytes(budget)
        try working.retain(relocation.workingBytes)
        func recordAbsence(_ authority: String, _ reason: String) throws {
            try working.retain(96 + authority.utf8.count + reason.utf8.count)
            unavailable.append(.init(authority: authority, reason: reason))
        }
        let databaseBytes = budget.measurement.metadataBytes
        var declaredObjectBytes: Int64 = 0
        func text(_ record: [String: Any], _ key: String) throws -> String {
            guard let value = record[key] as? String, !value.isEmpty else { throw StorageSnapshotFailure.unsupportedAuthority }; return value
        }
        func digest(_ value: Any?) throws -> String {
            guard let value = value as? String, value.utf8.count == 64,
                  value.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else { throw StorageSnapshotFailure.unsupportedAuthority }
            return value
        }
        let cleaned = try ManagedFileLoss.doneEvidenceOmissions(db,permitLegacyUnknownAbsence:permitLegacyUnknownAbsence,
            check:budget.check,requireEnvelope:working.requireEnvelope,retain:{try working.retain($0)})
        let losses = try ManagedFileLoss.load(db,check:budget.check,retain:{try working.retain($0)})
        func present(_ value: StorageSnapshotObject) throws -> Bool {
            if let checkManagedLoss {return try checkManagedLoss(value)}
            return try retainedExists(value.relativePath)
        }
        func omission(_ value: StorageSnapshotObject, useDoneCleanupReceipt: Bool,
                      lossAuthority: String?) throws -> String? {
            let authority = lossAuthority ?? value.authorities.first
            if let authority, ManagedFileLoss.recorded(losses,for:value,authority:authority) != nil,
               try !present(value) {return "managed_file_loss"}
            if useDoneCleanupReceipt, cleaned[Data(value.relativePath.utf8)]?.contains(where:{$0.matches(value)}) == true,
               try !present(value) {return "evidence_cleaned"}
            return nil
        }
        func add(_ value: StorageSnapshotObject, useDoneCleanupReceipt: Bool = true, assessOmission: Bool = true) throws {
            if assessOmission, let reason = try omission(value,useDoneCleanupReceipt:useDoneCleanupReceipt,lossAuthority:nil) {
                for authority in value.authorities {try recordAbsence(authority,reason)}
                return
            }
            for authority in value.authorities where attributions[value.relativePath]?.contains(authority) != true {
                try working.retain(64 + authority.utf8.count)
                attributions[value.relativePath, default: []].insert(authority)
            }
            if var prior = objects[value.relativePath] {
                guard prior.kind == value.kind,
                      prior.expectedSHA256 == nil || value.expectedSHA256 == nil || prior.expectedSHA256 == value.expectedSHA256,
                      prior.expectedSize == nil || value.expectedSize == nil || prior.expectedSize == value.expectedSize,
                      prior.executable == value.executable,prior.linkTarget == value.linkTarget else { throw StorageSnapshotFailure.unsupportedAuthority }
                prior = .init(relativePath:prior.relativePath,kind:prior.kind,expectedSHA256:prior.expectedSHA256 ?? value.expectedSHA256,expectedSize:prior.expectedSize ?? value.expectedSize,executable:prior.executable,linkTarget:prior.linkTarget,authorities:[])
                objects[value.relativePath] = prior
            } else {
                try working.retain(256 + value.relativePath.utf8.count + (value.linkTarget?.utf8.count ?? 0) + (value.expectedSHA256?.utf8.count ?? 0))
                var descriptor = value
                descriptor.authorities = []
                objects[value.relativePath] = descriptor
                let sum = declaredObjectBytes.addingReportingOverflow(value.expectedSize ?? Int64(value.linkTarget?.utf8.count ?? 0))
                guard !sum.overflow else { throw StorageSnapshotFailure.limit }
                declaredObjectBytes = sum.partialValue
            }
            budget.measurement.objects = objects.count
            let logical = databaseBytes.addingReportingOverflow(declaredObjectBytes)
            guard !logical.overflow else { throw StorageSnapshotFailure.limit }
            budget.measurement.bytes = logical.partialValue
            budget.measurement.lowerBound = true
            guard objects.count <= budget.maximumObjects else { throw budget.capacityFailure("snapshot_object_capacity") }
        }
        func regular(path: String, family: String, sha: String?, size: Int64?, executable: Bool = false,
                     authority: String, useDoneCleanupReceipt: Bool = true) throws {
            if let size, size < 0 { throw StorageSnapshotFailure.unsupportedAuthority }
            let decision = try relocation.decision(path, family: family, root: root)
            guard let relative = decision.relative else { try recordAbsence(authority, "outside_store_root"); return }
            try add(StorageSnapshotObject(relativePath: relative, kind: "file", expectedSHA256: sha,
                expectedSize: size, executable: executable, linkTarget: nil, authorities: [authority]),
                useDoneCleanupReceipt:useDoneCleanupReceipt)
            if let size, size > budget.maximumObjectBytes { throw budget.capacityFailure("snapshot_object_bytes") }
        }
        func capture(_ value: JSON, attribution: String) throws {
            let id = try text(value,"id"), path = try text(value,"snapshot_path")
            let decision = try relocation.decision(path,family:"source-captures",root:root)
            let capture = try captureEntries(value,relativeRoot:decision.relative,attribution:attribution,check:budget.check)
            if decision.relative == nil {try recordAbsence(attribution,"outside_store_root")}
            for authority in capture.deleted {try recordAbsence(authority,"captured_deleted")}
            guard decision.relative != nil else {try validateCapturedLinks(capture.objects);return}
            let lossAuthority = "source_capture:" + id
            var omitted: [String:String] = [:]
            for object in capture.objects {
                try budget.check()
                omitted[object.relativePath] = try omission(object,useDoneCleanupReceipt:true,lossAuthority:lossAuthority)
            }
            for object in capture.objects {
                try budget.check()
                let reason = omitted[object.relativePath]
                if reason != nil || !omittedCaptureDescriptors.isEmpty {
                    let key = Data(object.relativePath.utf8)
                    var descriptor = object
                    descriptor.authorities = []
                    if let known = omittedCaptureDescriptors[key], known != descriptor {
                        throw StorageSnapshotFailure.unsupportedAuthority
                    }
                    if let reason {
                        if let retained = objects[object.relativePath], retained != descriptor {
                            throw StorageSnapshotFailure.unsupportedAuthority
                        }
                        if omittedCaptureDescriptors[key] == nil {
                            try working.retain(192 + key.count + (descriptor.linkTarget?.utf8.count ?? 0))
                            omittedCaptureDescriptors[key] = descriptor
                        }
                        for authority in object.authorities {try recordAbsence(authority,reason)}
                        continue
                    }
                }
                try add(object,assessOmission:false)
                if let size = object.expectedSize, size > budget.maximumObjectBytes {throw budget.capacityFailure("snapshot_object_bytes")}
            }
        }
        let rows = try Row.fetchCursor(db, sql: "SELECT " + CommandRouter.canonicalRecordColumns + ", " + StorageSnapshotWorkingBytes.envelopeLength + " FROM records ORDER BY id")
        while let row = try rows.next() {
            try autoreleasepool {
                try budget.check()
                try working.requireEnvelope(row)
                let envelope = try GRDBRecordEnvelopeAdapter.decode(row)
                try MediaRecordRegistry.validateSnapshotEnvelope(envelope,db:db,check:budget.check,requireInput:working.requireInput)
                let id = envelope.id, type = envelope.type, value = envelope.object
                guard knownTypes.contains(type) else { throw StorageSnapshotFailure.unsupportedAuthority }
                // Keep the relocation plan's original field validation in this
                // single decode pass, even when no new relocation can be established.
                for field in try ManagedPathRelocation.fields(value,type:type) {
                    _ = try relocation.decision(field.stored,family:field.family,root:root)
                }
                let authority = type + ":" + id
                switch type {
                case "attachment":
                    let mode = try text(value, "mode")
                    if mode == "external_reference" { try working.retain(64 + authority.utf8.count); external.append(authority); return }
                    guard mode == "managed" else { throw StorageSnapshotFailure.unsupportedAuthority }
                    _ = try text(value, "project_id")
                    let availability = try text(value, "availability")
                    let loss = try AttachmentOriginalLoss.recorded(in:value)
                    if availability == "available" {
                        guard let size = (value["size"] as? NSNumber)?.int64Value else { throw StorageSnapshotFailure.unsupportedAuthority }
                        try regular(path: try text(value, "path"), family: "objects",
                            sha: try digest(value["sha256"]), size: size, authority: authority + ":original",
                            useDoneCleanupReceipt:checkUnsettledOriginal == nil)
                    } else if loss != nil && value["path"] == nil {
                        // A portable project import can retain a validated loss
                        // and preview without creating a local original path.
                        try recordAbsence(authority,availability)
                    } else if availability == CommandRouter.originalCleanupPending || loss != nil {
                        if loss == nil { _ = try text(value,"original_removal_receipt_id") }
                        let path = try text(value,"path")
                        guard let relative = try relocation.decision(path,family:"objects",root:root).relative,
                              let size = (value["size"] as? NSNumber)?.int64Value else {throw StorageSnapshotFailure.unsupportedAuthority}
                        if try retainedExists(relative) {
                            try regular(path:path,family:"objects",sha:try digest(value["sha256"]),size:size,
                                        authority:authority + ":original",useDoneCleanupReceipt:false)
                        } else {
                            try recordAbsence(authority,availability)
                        }
                    } else if ["original_cleaned", "original_missing", "unavailable", "damaged"].contains(availability) {
                        // Building a new generation refuses an unexplained ENOENT.
                        // Verification keeps the projection of older generations
                        // that omitted unavailable originals before settlement existed.
                        if availability != "original_cleaned", let checkUnsettledOriginal,
                           let path = value["path"] as? String,
                           let relative = try relocation.decision(path,family:"objects",root:root).relative,
                           try !checkUnsettledOriginal(relative) {
                            throw StorageSnapshotFailure.failed("fstatat",path:relative,root:root.path,code:ENOENT)
                        }
                        try recordAbsence(authority, availability)
                    } else { throw StorageSnapshotFailure.unsupportedAuthority }
                    if value["preview_path"] != nil {
                        let preview = try text(value, "preview_path")
                        try regular(path: preview, family: "objects", sha: nil, size: nil, authority: authority + ":preview")
                    }
                case "project":
                    if let rawAsset = value["icon_asset"] {
                        guard let asset = rawAsset as? [String: Any] else { throw StorageSnapshotFailure.unsupportedAuthority }
                        _ = try text(asset, "id")
                        try regular(path: try text(value, "icon_path"), family: "icons",
                            sha: try digest(asset["sha256"]), size: nil, authority: authority + ":icon")
                    } else if value["icon_path"] != nil { throw StorageSnapshotFailure.unsupportedAuthority }
                case "storage_job":
                    let kind = try text(value, "kind")
                    if kind == CommandRouter.ticketObjectDeletionKind {
                        // Inactive pages have no file authority. Active pages
                        // are enumerated through their exact logical receipt.
                        if value["cause"] as? String == TicketCleanupDescriptorPages.cause {break}
                        try CommandRouter.visitTicketObjectDeletionObjects(db,receipt:value) {entry in
                            try budget.check()
                            guard ["pending","retained"].contains(entry["state"] as? String ?? "") else {return}
                            if entry["representation"] as? String == "source_build_cache" {
                                guard let path = entry["relative_path"] as? String else {throw StorageSnapshotFailure.unsupportedAuthority}
                                let parts = try StorageObjectFiles.parts(path)
                                guard parts.count >= 2,parts[0] == "source-build-cache",parts[1].range(of:"^[0-9a-f]{64}$",options:.regularExpression) != nil else {throw StorageSnapshotFailure.unsupportedAuthority}
                                // Rebuildable cache is not required backup payload.
                                // Preserve its durable ownership/outcome metadata.
                                try recordAbsence(authority + ":" + path, "rebuildable_source_build_cache");return
                            }
                            guard let path = entry["relative_path"] as? String,let sha = entry["sha256"] as? String,let size = (entry["size"] as? NSNumber)?.int64Value else {return}
                            guard path.hasPrefix("objects/") || path.hasPrefix("source-captures/"),size >= 0 else {throw StorageSnapshotFailure.unsupportedAuthority}
                            if try retainedExists(path) {
                                try add(.init(relativePath:path,kind:try text(entry,"kind"),expectedSHA256:try digest(sha),expectedSize:entry["kind"] as? String == "symlink" ? nil : size,executable:entry["executable"] as? Bool == true,linkTarget:entry["link_target"] as? String,authorities:[authority + ":pending_deletion"]))
                            } else {try recordAbsence(authority + ":" + path, "deletion_object_absent")}
                        }
                        break
                    }
                    if ["archive_cleanup_delete", "archive_cleanup_cursor", "media_attachment_owner"].contains(kind) { break }
                    guard kind == "attachment_import", let state = value["state"] as? String,
                          ["reserved", "staging", "finalized", "committed", "repair_required", "settled"].contains(state) else { throw StorageSnapshotFailure.unsupportedAuthority }
                    if value["attachment_owner_id"] is String {
                        // Media staging is not committed ownership. Preserve job/plan metadata,
                        // and retain already published finals only as uncommitted recovery bytes.
                        // Successful reconciliation settles committed imports without a
                        // reason. Canceled/abandoned settled jobs remain recovery-only.
                        // Repair-required jobs also belong to canonical attachments,
                        // whose availability is authoritative for backup.
                        let captured = ["committed","repair_required"].contains(state) || state == "settled" && value["settled_reason"] == nil
                        if !captured, let raw = value["objects"] {
                            guard let entries = raw as? [JSON] else { throw StorageSnapshotFailure.unsupportedAuthority }
                            for object in entries {
                                try budget.check()
                                let final = try text(object,"final")
                                guard final.hasPrefix("objects/") else { throw StorageSnapshotFailure.unsupportedAuthority }
                                _ = try StorageObjectFiles.parts(final)
                                if try retainedExists(final) {
                                    guard let size = object["size"] as? NSNumber else { throw StorageSnapshotFailure.unsupportedAuthority }
                                    try regular(path:root.appendingPathComponent(final).path,family:"objects",sha:try digest(object["sha256"]),size:size.int64Value,authority:authority + ":uncommitted_recovery:" + (object["representation"] as? String ?? ""))
                                }
                            }
                            try recordAbsence(authority, "uncommitted_media_capture_staging_excluded")
                        }
                        break
                    }
                    // Receipt-less finalization is retained authority. Missing pending
                    // stages are absence, never permission to sweep unrelated files.
                    if ["reserved", "staging", "finalized"].contains(state) {
                        if let raw = value["objects"] {
                            guard let entries = raw as? [JSON] else { throw StorageSnapshotFailure.unsupportedAuthority }
                            for object in entries {
                                try budget.check()
                                let sha = try digest(object["sha256"])
                                guard let size = object["size"] as? NSNumber else { throw StorageSnapshotFailure.unsupportedAuthority }
                                for field in ["stage", "final"] {
                                    let path = try text(object,field)
                                    guard path.hasPrefix(field == "stage" ? "staging/attachment-imports/" : "objects/") else { throw StorageSnapshotFailure.unsupportedAuthority }
                                    _ = try StorageObjectFiles.parts(path)
                                    let required = state == "finalized" && field == "final" && object["representation"] as? String == "original"
                                    if try required || retainedExists(path) {
                                        try regular(path:root.appendingPathComponent(path).path,family:field == "stage" ? "staging" : "objects",
                                            sha:sha,size:size.int64Value,authority:authority + ":" + field + ":" + (object["representation"] as? String ?? ""),
                                            useDoneCleanupReceipt:!required)
                                    } else {
                                        try recordAbsence(authority + ":" + field + ":" + (object["representation"] as? String ?? ""),"pending_not_materialized")
                                    }
                                }
                            }
                        } else if state == "finalized" { throw StorageSnapshotFailure.unsupportedAuthority }
                    }
                case "source_capture": try capture(value, attribution: authority)
                case "manifest":
                    if let rawEvidence = value["evidence"] {
                        guard let evidence = rawEvidence as? [String: Any] else { throw StorageSnapshotFailure.unsupportedAuthority }
                        if let rawSource = evidence["source_capture"] {
                            guard let source = rawSource as? [String: Any] else { throw StorageSnapshotFailure.unsupportedAuthority }
                            try capture(source, attribution: authority)
                        }
                    }
                case "source_execution":
                    let state = try text(value, "state")
                    guard ["passed", "failed", "stale", "completed", "canceled", "stopped"].contains(state),
                          value["process_stop_unverified"] as? Bool != true else { throw StorageSnapshotFailure.unsupportedAuthority }
                    if value["output_path"] != nil {
                        let output = try text(value, "output_path")
                        _ = try text(value, "project_id")
                        try regular(path: output, family: "source-executions",
                            sha: try digest(value["output_sha256"]), size: nil, authority: authority + ":output")
                    } else { try recordAbsence(authority, "output_not_recorded") }
                default: break
                }
            }
        }
        // Schema5 summaryless legacy receipts keep their exact historical list
        // as a managed immutable catalog. It is history, never backup-copy authority.
        let catalogs = try Row.fetchCursor(db,sql:"SELECT key,value AS catalog,length(CAST(value AS BLOB)) AS snapshot_envelope_bytes FROM metadata WHERE key GLOB 'backup-historical-catalog:*'")
        while let row = try catalogs.next() {
            try budget.check()
            try working.requireEnvelope(row)
            let catalog = jsonObject(row["catalog"] as String)
            guard let path = catalog["path"] as? String,path.hasPrefix("objects/backup-catalogs/"),let sha = catalog["sha256"] as? String,
                  let size = catalog["size"] as? NSNumber,size.int64Value >= 0 else {throw StorageSnapshotFailure.unsupportedAuthority}
            try regular(path:path,family:"objects",sha:try digest(sha),size:size.int64Value,authority:"metadata:" + (row["key"] as String) + ":historical_catalog")
        }
        let ordered = try objects.values.map { descriptor in
            try budget.check()
            var descriptor = descriptor
            descriptor.authorities = attributions[descriptor.relativePath, default: []].sorted()
            return descriptor
        }.sorted { $0.relativePath < $1.relativePath }
        // Include exact absent capture descriptors when proving the closed
        // graph. A retained link still carries its real bytes, even when an
        // authorized missing target means it will be dangling after restore.
        // Nothing traverses a live link during copy, verification or restore.
        let missingCaptureObjects = omittedCaptureDescriptors.values.filter {objects[$0.relativePath] == nil}
        try validateCapturedLinks(ordered + missingCaptureObjects)
        return .init(objects: ordered,
            unavailable: unavailable.sorted { $0.authority < $1.authority }, externalReferences: external.sorted())
    }
}
