import CoreFoundation
import CryptoKit
import Foundation
import GRDB

private let historicalCatalogFamily = "historical_backup_catalog"
private let sourceCaptureFamily = "source_capture"

private func managedMissingDigest(_ components: [Data]) -> Data {
    var framed = Data()
    for component in components {
        framed.append(component)
        framed.append(0)
    }
    return Data(SHA256.hash(data:framed))
}

private func managedFileProof(_ descriptor: StorageSnapshotObject) -> Data {
    managedMissingDigest([descriptor.kind, descriptor.expectedSHA256 ?? "",
        descriptor.expectedSize.map(String.init) ?? "", descriptor.linkTarget ?? "",
        descriptor.executable ? "1" : "0"].map {Data($0.utf8)})
}

private struct ManagedCaptureObservation {
    let immutableProof: Data?
    let issue: ManagedFileIssueState?
}

/// File names and record IDs are binary identities even when Swift considers
/// two different Unicode spellings equal.
private struct ManagedFileIssuePosition: Comparable, Hashable {
    private let components: [Data]

    init(family: String, recordID: String, path: String?) {
        components = [family,recordID,path ?? ""].map {Data($0.utf8)}
    }

    init?(_ values: [String]) {
        guard values.count == 3 else {return nil}
        components = values.map {Data($0.utf8)}
    }

    var values: [String] {components.map {String(decoding:$0,as:UTF8.self)}}
    var digest: Data {managedMissingDigest(components)}

    static func < (lhs: Self, rhs: Self) -> Bool {
        for (left,right) in zip(lhs.components,rhs.components) where left != right {
            return left.lexicographicallyPrecedes(right)
        }
        return false
    }
}

private enum ManagedFileIssueState: String {
    case unsettled
    case settled
    case uncheckable
}

private struct ManagedFileIssueCounts {
    var missing = 0
    var unsettled = 0
    var uncheckable = 0

    mutating func add(_ state: ManagedFileIssueState, delta: Int = 1) {
        switch state {
        case .unsettled:
            missing += delta
            unsettled += delta
        case .settled: missing += delta
        case .uncheckable: uncheckable += delta
        }
    }

    var json: JSON {["missing_count":missing,"unsettled_count":unsettled,"uncheckable_count":uncheckable]}
}

extension CommandRouter {
    private func managedFileIssuePath(_ path: String?) -> String? {
        guard let path, path.utf8.count <= 4096, let parts = try? StorageObjectFiles.parts(path),
              parts.joined(separator:"/").utf8.elementsEqual(path.utf8) else {return nil}
        return path
    }

    private func managedFileIssueRow(family: String, recordID: String, projectID: String?, taskID: String?, revision: Int?,
                                     path: String?, state: ManagedFileIssueState, reason: String? = nil) -> JSON {
        var row: JSON = [
            "family":family,"record_id":recordID,"project_id":projectID as Any? ?? NSNull(),
            "task_id":taskID as Any? ?? NSNull(),"revision":revision as Any? ?? NSNull(),
            "relative_path":path as Any? ?? NSNull(),"state":state.rawValue
        ]
        row["reason"] = reason
        if family == sourceCaptureFamily, state == .settled {row["capture_state"] = "incomplete"}
        return row
    }

    private func managedFileIssueRow(_ required: ManagedFileRequirement, _ state: ManagedFileIssueState,
                                     reason: String? = nil) -> JSON {
        var row = managedFileIssueRow(family:required.family,recordID:required.recordID,projectID:required.projectID,
                            taskID:required.taskID,revision:required.revision,path:managedFileIssuePath(required.descriptor.relativePath),
                            state:state,reason:reason)
        row["authority_record_id"] = required.authorityRecordID
        return row
    }

    private func recordedManagedFileLoss(_ db: Database, _ required: ManagedFileRequirement) throws -> ManagedFileLoss? {
        guard let saved = try ManagedFileLoss.recorded(db,for:required.descriptor,authority:required.authority) else {return nil}
        guard saved.family == required.family, saved.recordID.utf8.elementsEqual(required.recordID.utf8),
              saved.projectID.map({Data($0.utf8)}) == required.projectID.map({Data($0.utf8)}) else {
            throw StorageSnapshotFailure.unsupportedAuthority
        }
        return saved
    }

    func listMissingManagedFiles(_ db: Database, _ params: JSON, _ caller: Caller) throws -> JSON {
        try worker(caller)
        let project = try scope(db,params,caller)
        let includeGlobal: Bool
        if let value = params["include_global"] {
            try owner(caller)
            guard let flag = value as? NSNumber, CFGetTypeID(flag) == CFBooleanGetTypeID() else {
                throw CoreError("INVALID_INPUT","include_global must be a boolean.")
            }
            includeGlobal = flag.boolValue
        } else {includeGlobal = false}
        let limit = params["limit"] == nil ? 100 : (try? ArchiveCleanupJob.integer(params["limit"]))
        guard let limit, (1...200).contains(limit) else {throw CoreError("INVALID_INPUT","limit must be between 1 and 200.")}

        let identity: JSON = ["method":"storage_missing_list","project_id":project,"include_global":includeGlobal,
            "scope":try authorizationScope(db,caller),"workspace":caller.workspace ?? "",
            "generation":try callerSessionGeneration(db,caller,project:project)]
        let binding = SealedCursor.binding(principal:caller.principal,scope:try jsonString(identity),incarnation:incarnation)
        let after: ManagedFileIssuePosition?
        if params["after"] != nil {
            let token = try text(params,"after",max:32768)
            let cursor = try MediaQueryCursor.open(token,binding:binding,key:cursorKey)
            guard let key = cursor["position"] as? [String], let position = ManagedFileIssuePosition(key) else {
                throw CoreError("CURSOR_RESET","Rerun the managed-file census.")
            }
            after = position
        } else {after = nil}

        let files = try StorageObjectFiles(root:root,walkDirectories:true)
        let families = ManagedFileRequirements.families.filter {includeGlobal || $0 != historicalCatalogFamily}
        var byFamily = Dictionary(uniqueKeysWithValues:families.map {($0,ManagedFileIssueCounts())})
        var totals = ManagedFileIssueCounts()
        var captures: [Data:ManagedCaptureObservation] = [:]
        var page: [(ManagedFileIssuePosition,JSON)] = []
        var hasMore = false
        func count(_ family: String, _ state: ManagedFileIssueState, delta: Int = 1) {
            totals.add(state,delta:delta)
            byFamily[family,default:ManagedFileIssueCounts()].add(state,delta:delta)
        }
        func report(_ position: ManagedFileIssuePosition, family: String, state: ManagedFileIssueState,
                    replacing previous: ManagedFileIssueState? = nil, row: () -> JSON) {
            if let previous {count(family,previous,delta:-1)}
            count(family,state)
            if let after, !(after < position) {return}
            if previous != nil, let index = page.firstIndex(where: {$0.0 == position}) {
                page[index].1 = row()
                return
            }
            if page.count == Int(limit), let last = page.last, !(position < last.0) {hasMore = true;return}
            let index = page.firstIndex {position < $0.0} ?? page.endIndex
            page.insert((position,row()),at:index)
            if page.count > Int(limit) {page.removeLast();hasMore = true}
        }
        // Keep only compact identities/proof and prior issue state. A nested
        // copy cannot override a canonical capture's different requirement.
        func hasObservedCapture(_ position: ManagedFileIssuePosition, key: Data, proof: Data?,
                                conflict: () -> JSON) throws -> Bool {
            guard let previous = captures[key] else {
                guard captures.count < StorageSnapshotBudget.objectLimit else {
                    throw CoreError("CAPACITY_EXCEEDED","The managed-file census exceeds its capture-object limit.")
                }
                return false
            }
            guard previous.immutableProof != nil, previous.immutableProof != proof else {return true}
            captures[key] = .init(immutableProof:nil,issue:.uncheckable)
            report(position,family:sourceCaptureFamily,state:.uncheckable,replacing:previous.issue,row:conflict)
            return true
        }
        try ManagedFileRequirements.visit(db,root:root,projectID:project,includeGlobal:includeGlobal) { candidate in
            switch candidate {
            case .failure(let invalid):
                let path = managedFileIssuePath(invalid.relativePath)
                let position = ManagedFileIssuePosition(family:invalid.family,recordID:invalid.recordID,path:path)
                func row() -> JSON {
                    managedFileIssueRow(family:invalid.family,recordID:invalid.recordID,projectID:invalid.projectID,
                        taskID:invalid.taskID,revision:invalid.revision,path:path,state:.uncheckable,reason:"record_uncheckable")
                }
                if invalid.family == sourceCaptureFamily {
                    let key = position.digest
                    if try hasObservedCapture(position,key:key,proof:nil,conflict:row) {return}
                    captures[key] = .init(immutableProof:nil,issue:.uncheckable)
                }
                report(position,family:invalid.family,state:.uncheckable,row:row)
            case .success(let required):
                let path = managedFileIssuePath(required.descriptor.relativePath)
                let position = ManagedFileIssuePosition(family:required.family,recordID:required.recordID,path:path)
                let captureKey = required.family == sourceCaptureFamily ? position.digest : nil
                let proof = captureKey == nil ? nil : managedFileProof(required.descriptor)
                if let captureKey, try hasObservedCapture(position,key:captureKey,proof:proof,conflict:{
                    managedFileIssueRow(required,.uncheckable,reason:"record_uncheckable")
                }) {return}
                let state: ManagedFileIssueState
                let reason: String?
                let recorded: ManagedFileLoss?
                do {
                    guard path != nil else {throw StorageSnapshotFailure.unsupportedAuthority}
                    if try ManagedFileLoss.exists(files,descriptor:required.descriptor) {
                        if let captureKey {captures[captureKey] = .init(immutableProof:proof,issue:nil)}
                        return
                    }
                    if required.intentionallyCleaned {
                        if let captureKey {captures[captureKey] = .init(immutableProof:proof,issue:nil)}
                        return
                    }
                    recorded = try recordedManagedFileLoss(db,required)
                    state = required.alreadySettled || recorded != nil ? .settled : .unsettled
                    reason = nil
                } catch {
                    state = .uncheckable
                    reason = "file_or_loss_uncheckable"
                    recorded = nil
                }
                if let captureKey {captures[captureKey] = .init(immutableProof:proof,issue:state)}
                report(position,family:required.family,state:state) {
                    var row = managedFileIssueRow(required,state,reason:reason)
                    row["loss"] = recorded?.json
                    return row
                }
            }
        }
        try files.finishWalk()
        var result = totals.json
        result["project_id"] = project
        result["checked_at"] = now()
        result["families"] = byFamily.mapValues(\.json)
        result["files"] = page.map(\.1)
        if hasMore, let position = page.last?.0 {
            result["next_after"] = try MediaQueryCursor.seal(
                ["created":Date().timeIntervalSince1970,"position":position.values],binding:binding,key:cursorKey)
        } else {result["next_after"] = NSNull()}
        return result
    }

    // The ordinary write path holds the store's object gate and the writer
    // transaction until the loss, event, and command replay receipt commit.
    func settleMissingManagedFile(_ db: Database, _ params: JSON, _ caller: Caller) throws -> JSON {
        try worker(caller)
        let family = try text(params,"family",max:100), recordID = try text(params,"record_id",max:300)
        guard ManagedFileRequirements.families.contains(family) else {
            throw CoreError("INVALID_INPUT","Unknown managed file family.")
        }
        let authorityRecordID: String?
        if params["authority_record_id"] != nil {
            guard family == sourceCaptureFamily else {
                throw CoreError("INVALID_INPUT","authority_record_id is only used for embedded source captures.")
            }
            authorityRecordID = try text(params,"authority_record_id",max:300)
        } else {authorityRecordID = nil}
        let path = try text(params,"relative_path",max:4096)
        guard managedFileIssuePath(path) != nil else {
            throw CoreError("INVALID_INPUT","relative_path must be an exact store-relative pathname.")
        }
        let global = family == historicalCatalogFamily
        let project: String
        if global {
            try owner(caller)
            // This family visits installation metadata only.
            project = params["project_id"] == nil ? "" : try scope(db,params,caller)
        } else {
            project = try scope(db,params,caller)
            try requireAgentEditAuthority(db,project:record(db,project,type:"project"),caller:caller)
        }

        var required: ManagedFileRequirement?
        var matchedManifestAuthority = false
        try ManagedFileRequirements.visit(db,root:root,projectID:project,family:family,recordID:recordID,includeGlobal:global,
                                          authorityRecordID:authorityRecordID,relativePath:path) { candidate in
            switch candidate {
            case .failure(let invalid):
                if invalid.relativePath == nil || invalid.relativePath?.utf8.elementsEqual(path.utf8) == true {
                    throw CoreError("MANAGED_FILE_INSPECTION_FAILED","Checklist could not validate the stored file descriptor.")
                }
            case .success(let matched):
                guard matched.descriptor.relativePath.utf8.elementsEqual(path.utf8) else {return}
                guard matched.family == family, matched.recordID.utf8.elementsEqual(recordID.utf8),
                      global ? matched.projectID == nil : matched.projectID?.utf8.elementsEqual(project.utf8) == true else {
                    throw CoreError("MANAGED_FILE_NOT_SETTLEABLE","This file is outside the selected record scope.")
                }
                if let authorityRecordID,
                   matched.authorityRecordID?.utf8.elementsEqual(authorityRecordID.utf8) == true {
                    matchedManifestAuthority = true
                }
                if let required {
                    guard required.authority.utf8.elementsEqual(matched.authority.utf8),
                          managedFileProof(required.descriptor) == managedFileProof(matched.descriptor) else {
                        throw CoreError("MANAGED_FILE_INSPECTION_FAILED","Two authorities disagree on the stored file descriptor.")
                    }
                } else {required = matched}
            }
        }
        guard let required, authorityRecordID == nil || matchedManifestAuthority else {
            throw CoreError("MANAGED_FILE_NOT_SETTLEABLE","This pathname is not a current required file of the selected record.")
        }
        if let expected = params["expected_revision"] {
            guard let supplied = try? ArchiveCleanupJob.integer(expected), supplied > 0 else {
                throw CoreError("INVALID_INPUT","expected_revision must be a positive integer.")
            }
            guard let revision = required.revision else {throw CoreError("INVALID_INPUT","This file has no record revision.")}
            guard supplied == Int64(revision) else {
                throw CoreError("REVISION_CONFLICT","The record changed. Refresh the managed-file census.",
                                details:["current_revision":revision])
            }
        }

        var result = managedFileIssueRow(required,.settled)
        if family == "attachment_original" {
            var original: JSON = ["project_id":project,"attachment_id":recordID]
            original["expected_revision"] = params["expected_revision"]
            let settled = try settleMissingAttachmentOriginal(db,original,caller)
            result["revision"] = settled["revision"]
            guard var receipt = settled["original_loss"] as? JSON else {throw StorageSnapshotFailure.unsupportedAuthority}
            receipt["format"] = 1
            receipt["family"] = family
            receipt["record_id"] = recordID
            receipt["relative_path"] = path
            receipt["kind"] = required.descriptor.kind
            receipt["state"] = ManagedFileIssueState.settled.rawValue
            receipt["project_id"] = required.projectID
            receipt["task_id"] = required.taskID
            result["loss"] = receipt
            return result
        }

        let present: Bool
        do {present = try ManagedFileLoss.exists(StorageObjectFiles(root:root),descriptor:required.descriptor)}
        catch {throw CoreError("MANAGED_FILE_INSPECTION_FAILED","Checklist could not prove that the managed file is absent.")}
        guard !present else {throw CoreError("MANAGED_FILE_PRESENT","The managed file is still present.")}
        if let previous = try recordedManagedFileLoss(db,required) {
            result["loss"] = previous.json
            return result
        }
        let receipt = try ManagedFileLoss.record(db,requirement:required,foundAt:now())
        try event(db,caller:caller,project:required.projectID,entity:required.taskID ?? required.recordID,kind:"storage_managed_file_loss_settled",
                  data:["family":family,"record_id":recordID,"relative_path":path,"loss":receipt.json])
        result["loss"] = receipt.json
        return result
    }
}
