import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

extension EvidenceAuthorityTests {
    func testCL529cManagedCaptureCensusAndSettlementPreserveBackupAndHistory() throws {
        try sourceFixture()
        let project = try project(), task = try ready(project), attempt = try claim(project,task)
        let worker = try native(project,"Managed-file census",domain:"codex:529:3:0")
        let otherWorker = try native(project,"Other managed-file census",domain:"codex:529:4:0")
        let submitted = try submitSource(project,attempt)
        let projectID = try XCTUnwrap(project["id"] as? String)
        let taskID = try XCTUnwrap(task["id"] as? String)
        let manifestID = try XCTUnwrap(submitted["manifest_id"] as? String)
        let manifest = try router.dbQueue.read {try router.record($0,manifestID,type:"manifest")}
        let evidence = try XCTUnwrap(manifest["evidence"] as? JSON)
        let embedded = try XCTUnwrap(evidence["source_capture"] as? JSON)
        let captureID = try XCTUnwrap(embedded["id"] as? String)
        let capture = try router.dbQueue.read {try router.record($0,captureID,type:"source_capture")}
        let sourcePath = try XCTUnwrap(capture["snapshot_path"] as? String)
        let base = try router.managedRelative(sourcePath,family:"source-captures")
        let records = try XCTUnwrap(capture["files"] as? [JSON])
        let missingNames = ["tracked.txt","untracked.txt"]
        let detached = directory.appendingPathComponent("detached-managed-capture")
        try FileManager.default.createDirectory(at:detached,withIntermediateDirectories:true)
        for name in missingNames {
            try FileManager.default.moveItem(at:storeRoot.appendingPathComponent(base + "/" + name),
                                             to:detached.appendingPathComponent(name))
        }

        let catalog = router.toolCatalog(worker)
        let list = try XCTUnwrap(catalog.first {$0["name"] as? String == "storage_missing_list"})
        let listAnnotations = try XCTUnwrap(list["annotations"] as? JSON)
        XCTAssertEqual(listAnnotations["readOnlyHint"] as? Bool,true)
        let settle = try XCTUnwrap(catalog.first {$0["name"] as? String == "storage_missing_settle"})
        let settleAnnotations = try XCTUnwrap(settle["annotations"] as? JSON)
        XCTAssertEqual(settleAnnotations["readOnlyHint"] as? Bool,false)

        var initial: JSON = ["project_id":projectID,"limit":1]
        let first = try call("storage_missing_list",initial,worker)
        XCTAssertEqual(first["missing_count"] as? Int,2)
        XCTAssertEqual(first["unsettled_count"] as? Int,2)
        XCTAssertEqual(first["uncheckable_count"] as? Int,0)
        let families = try XCTUnwrap(first["families"] as? [String:JSON])
        XCTAssertEqual(families["source_capture"]?["missing_count"] as? Int,2)
        let firstRows = try XCTUnwrap(first["files"] as? [JSON])
        XCTAssertEqual(firstRows.count,1)
        let firstRow = try XCTUnwrap(firstRows.first)
        XCTAssertEqual(firstRow["relative_path"] as? String,base + "/tracked.txt")
        XCTAssertEqual(firstRow["record_id"] as? String,captureID)
        XCTAssertEqual(firstRow["task_id"] as? String,taskID)
        XCTAssertEqual(firstRow["revision"] as? Int,capture["revision"] as? Int)
        XCTAssertEqual(firstRow["state"] as? String,"unsettled")
        initial["after"] = try XCTUnwrap(first["next_after"] as? String)
        assertCode("CURSOR_RESET") {_ = try call("storage_missing_list",initial,otherWorker)}
        let second = try call("storage_missing_list",initial,worker)
        XCTAssertEqual(second["missing_count"] as? Int,2,"Counts cover the full scope on each page.")
        XCTAssertTrue(second["next_after"] is NSNull)
        let secondRow = try XCTUnwrap((second["files"] as? [JSON])?.first)
        XCTAssertEqual(secondRow["relative_path"] as? String,base + "/untracked.txt")

        XCTAssertThrowsError(try call("backup_create",["path":directory.appendingPathComponent("unsettled-managed-backup").path])) {
            let error = $0 as? CoreError
            XCTAssertEqual(error?.code,"BACKUP_IO_ERROR")
            XCTAssertEqual(error?.details["reason"] as? String,"file_missing")
        }

        func selection(_ row: JSON) throws -> JSON {
            ["project_id":projectID,"family":"source_capture","record_id":captureID,
             "relative_path":try XCTUnwrap(row["relative_path"] as? String),
             "expected_revision":try XCTUnwrap(row["revision"] as? Int)]
        }
        var stale = try selection(firstRow)
        stale["expected_revision"] = try XCTUnwrap(capture["revision"] as? Int) + 1
        assertCode("REVISION_CONFLICT") {_ = try call("storage_missing_settle",stale,worker)}
        var present = try selection(firstRow)
        present["relative_path"] = base + "/scripts/validate-plan.py"
        assertCode("MANAGED_FILE_PRESENT") {_ = try call("storage_missing_settle",present,worker)}

        let displaced = storeRoot.appendingPathComponent(base + "/untracked.txt")
        try FileManager.default.createSymbolicLink(at:displaced,withDestinationURL:detached.appendingPathComponent("untracked.txt"))
        let uncertain = try call("storage_missing_list",["project_id":projectID],worker)
        XCTAssertEqual(uncertain["uncheckable_count"] as? Int,1)
        XCTAssertEqual(uncertain["missing_count"] as? Int,1)
        assertCode("MANAGED_FILE_INSPECTION_FAILED") {_ = try call("storage_missing_settle",selection(secondRow),worker)}
        try FileManager.default.moveItem(at:displaced,to:detached.appendingPathComponent("substitute-link"))

        for (index,row) in [firstRow,secondRow].enumerated() {
            let command = UUID().uuidString, parameters = try selection(row)
            let result = try call("storage_missing_settle",parameters,worker,command:command)
            XCTAssertEqual(result["capture_state"] as? String,"incomplete")
            XCTAssertEqual(result["state"] as? String,"settled")
            let loss = try XCTUnwrap(result["loss"] as? JSON)
            let known = try XCTUnwrap(records.first {$0["path"] as? String == missingNames[index]})
            XCTAssertEqual(loss["last_known_sha256"] as? String,known["sha256"] as? String)
            XCTAssertEqual(int(loss,"last_known_size"),int(known,"size"))
            XCTAssertNotNil((loss["found_at"] as? String).flatMap(StoredClock.shared.date(from:)))
            XCTAssertEqual(try jsonString(call("storage_missing_settle",parameters,worker,command:command)),try jsonString(result))
        }
        let reconciled = try call("storage_missing_list",["project_id":projectID],worker)
        XCTAssertEqual(reconciled["missing_count"] as? Int,2)
        XCTAssertEqual(reconciled["unsettled_count"] as? Int,0)
        let reconciledRows = try XCTUnwrap(reconciled["files"] as? [JSON])
        XCTAssertEqual(reconciledRows.compactMap {$0["capture_state"] as? String},["incomplete","incomplete"])
        XCTAssertTrue(reconciledRows.allSatisfy {$0["loss"] is JSON})
        try router.dbQueue.read {db in
            XCTAssertEqual(try jsonString(router.record(db,captureID,type:"source_capture")),try jsonString(capture))
            XCTAssertEqual(try jsonString(router.record(db,manifestID,type:"manifest")),try jsonString(manifest))
        }

        let destination = directory.appendingPathComponent("settled-managed-backup")
        XCTAssertEqual(try call("backup_create",["path":destination.path])["status"] as? String,"complete")
        let preview = try call("restore_preview",["path":destination.path])
        XCTAssertEqual(preview["state"] as? String,"complete")
        let copied = destination.appendingPathComponent("managed/" + base + "/scripts/validate-plan.py")
        XCTAssertEqual(try Data(contentsOf:copied),try Data(contentsOf:storeRoot.appendingPathComponent(base + "/scripts/validate-plan.py")))
        for name in missingNames {
            XCTAssertTrue(FileManager.default.fileExists(atPath:detached.appendingPathComponent(name).path))
            XCTAssertFalse(FileManager.default.fileExists(atPath:destination.appendingPathComponent("managed/" + base + "/" + name).path))
        }
    }

    func testCL529cConflictingSourceCaptureAliasRemainsUncheckable() throws {
        try sourceFixture()
        let project = try project(), task = try ready(project), attempt = try claim(project,task)
        let worker = try native(project,"Conflicting capture proof",domain:"codex:529:6:0")
        let submitted = try submitSource(project,attempt)
        let projectID = try XCTUnwrap(project["id"] as? String)
        let manifestID = try XCTUnwrap(submitted["manifest_id"] as? String)
        let manifest = try router.dbQueue.read {try router.record($0,manifestID,type:"manifest")}
        let evidence = try XCTUnwrap(manifest["evidence"] as? JSON)
        let embedded = try XCTUnwrap(evidence["source_capture"] as? JSON)
        let captureID = try XCTUnwrap(embedded["id"] as? String)
        let base = try router.managedRelative(try XCTUnwrap(embedded["snapshot_path"] as? String),family:"source-captures")
        let path = base + "/tracked.txt"

        // Exercise alternate historical descriptors in the disposable store.
        // Both the canonical and embedded captures refer to the same pathname.
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) {
                var capture = try router.record(db,captureID,type:"source_capture")
                var entries = try XCTUnwrap(capture["files"] as? [JSON])
                let index = try XCTUnwrap(entries.firstIndex {$0["path"] as? String == "tracked.txt"})
                let original = try XCTUnwrap(entries[index]["sha256"] as? String)
                entries[index]["sha256"] = String(repeating:original.hasPrefix("a") ? "b" : "a",count:64)
                capture["files"] = entries
                try router.save(db,router.revised(capture),type:"source_capture")
                return .commit
            }
        }

        let report = try call("storage_missing_list",["project_id":projectID],worker)
        XCTAssertEqual(report["missing_count"] as? Int,0)
        XCTAssertEqual(report["uncheckable_count"] as? Int,1)
        let issues = try XCTUnwrap(report["files"] as? [JSON])
        XCTAssertEqual(issues.first?["relative_path"] as? String,path)
        XCTAssertEqual(issues.first?["state"] as? String,"uncheckable")
        XCTAssertNil(issues.first?["loss"])
        let selection: JSON = ["project_id":projectID,"family":"source_capture","record_id":captureID,
                               "authority_record_id":manifestID,"relative_path":path]
        assertCode("MANAGED_FILE_INSPECTION_FAILED") {_ = try call("storage_missing_settle",selection,worker)}
    }

    func testCL529cOwnerCanSettleHistoricalCatalogWithoutProject() throws {
        let project = try project()
        let worker = try native(project,"Historical catalog scope",domain:"codex:529:7:0")
        let recordID = "backup-historical-catalog:" + UUID().uuidString.lowercased()
        let path = "objects/backup-catalogs/" + UUID().uuidString.lowercased() + ".json"
        let bytes = Data("historical list".utf8)
        let descriptor: JSON = ["path":path,"sha256":StorageObjectFiles.sha(bytes),"size":bytes.count]
        try router.dbQueue.write {db in
            try db.execute(sql:"INSERT INTO metadata(key,value) VALUES (?,?)",arguments:[recordID,try jsonString(descriptor)])
        }

        let settlement: JSON = ["family":"historical_backup_catalog","record_id":recordID,"relative_path":path]
        var workerInput = settlement
        workerInput["project_id"] = project["id"]
        assertCode("HUMAN_CHANNEL_REQUIRED") {_ = try call("storage_missing_settle",workerInput,worker)}

        let result = try call("storage_missing_settle",settlement)
        XCTAssertEqual(result["family"] as? String,"historical_backup_catalog")
        XCTAssertEqual(result["record_id"] as? String,recordID)
        XCTAssertTrue(result["project_id"] is NSNull)
        let loss = try XCTUnwrap(result["loss"] as? JSON)
        XCTAssertEqual(loss["last_known_sha256"] as? String,descriptor["sha256"] as? String)
        XCTAssertEqual((loss["last_known_size"] as? NSNumber)?.intValue,bytes.count)
        let census = try call("storage_missing_list",["project_id":project["id"]!,"include_global":true])
        let families = try XCTUnwrap(census["families"] as? [String:JSON])
        XCTAssertEqual(families["historical_backup_catalog"]?["missing_count"] as? Int,1)
        XCTAssertEqual(families["historical_backup_catalog"]?["unsettled_count"] as? Int,0)
    }

    func testCL529cGenericOriginalSettlementReusesOriginalLossReceipt() throws {
        let project = try project(), task = try ready(project)
        let worker = try native(project,"Generic original loss",domain:"codex:529:5:0")
        let source = workspace.appendingPathComponent("retained-before-loss.txt")
        let bytes = Data("known at attachment".utf8)
        try bytes.write(to:source)
        let projectID = try XCTUnwrap(project["id"] as? String)
        let attachment = try call("attachment_add",["project_id":projectID,"task_id":task["id"]!,"path":source.path])
        let attachmentID = try XCTUnwrap(attachment["id"] as? String)
        let original = URL(fileURLWithPath:try XCTUnwrap(attachment["path"] as? String))
        let relative = try router.managedRelative(original.path,family:"objects")
        let retained = directory.appendingPathComponent("original-detached")
        try FileManager.default.moveItem(at:original,to:retained)

        let report = try call("storage_missing_list",["project_id":projectID],worker)
        let issue = try XCTUnwrap((report["files"] as? [JSON])?.first)
        XCTAssertEqual(issue["family"] as? String,"attachment_original")
        XCTAssertEqual(issue["record_id"] as? String,attachmentID)
        XCTAssertEqual(issue["relative_path"] as? String,relative)
        let selection: JSON = ["project_id":projectID,"family":"attachment_original","record_id":attachmentID,
                               "relative_path":relative,"expected_revision":try XCTUnwrap(issue["revision"] as? Int)]
        var mismatched = selection
        mismatched["relative_path"] = relative + ".other"
        assertCode("MANAGED_FILE_NOT_SETTLEABLE") {_ = try call("storage_missing_settle",mismatched,worker)}

        let reply = try call("storage_missing_settle",selection,worker)
        let generic = try XCTUnwrap(reply["loss"] as? JSON)
        XCTAssertEqual(generic["family"] as? String,"attachment_original")
        XCTAssertEqual(generic["last_known_sha256"] as? String,attachment["sha256"] as? String)
        let originalReceipt = try call("attachment_missing_settle",["project_id":projectID,"attachment_id":attachmentID],worker)
        let legacy = try XCTUnwrap(originalReceipt["original_loss"] as? JSON)
        XCTAssertEqual(generic["found_at"] as? String,legacy["found_at"] as? String)
        XCTAssertEqual(int(generic,"last_known_size"),bytes.count)
        XCTAssertEqual(try call("storage_missing_list",["project_id":projectID],worker)["unsettled_count"] as? Int,0)
        XCTAssertEqual(try Data(contentsOf:retained),bytes)
    }
}
