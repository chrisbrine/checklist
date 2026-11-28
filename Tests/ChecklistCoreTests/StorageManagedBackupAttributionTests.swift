import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class StorageManagedBackupAttributionTests: XCTestCase {
    private func assertNamedRefusal(_ fixture: StorageFixture, relative: String, expected: [String:String],
                                    file: StaticString = #filePath, line: UInt = #line) throws {
        let command = UUID().uuidString.lowercased()
        let destination = fixture.base.appendingPathComponent("missing-file-backup")
        XCTAssertThrowsError(try fixture.call("backup_create",["path":destination.path],command:command),file:file,line:line) {
            let error = $0 as? CoreError
            XCTAssertEqual(error?.code,"BACKUP_IO_ERROR",file:file,line:line)
            XCTAssertEqual(error?.details["reason"] as? String,"file_missing",file:file,line:line)
            XCTAssertEqual(error?.details["relative_path"] as? String,relative,file:file,line:line)
            for (key,value) in expected {XCTAssertEqual(error?.details[key] as? String,value,key,file:file,line:line)}
            XCTAssertTrue((error?.details["next_step"] as? String ?? "").contains("storage_missing_settle"),file:file,line:line)
        }
        let status = try XCTUnwrap(fixture.call("storage_status")["data"] as? JSON,file:file,line:line)
        let attention = try XCTUnwrap(status["backup_missing_attachment_attention"] as? JSON,file:file,line:line)
        XCTAssertEqual(attention["command_id"] as? String,command,file:file,line:line)
        XCTAssertEqual(attention["relative_path"] as? String,relative,file:file,line:line)
        for (key,value) in expected {XCTAssertEqual(attention[key] as? String,value,key,file:file,line:line)}
        let service = try XCTUnwrap(fixture.call("service_info")["data"] as? JSON,file:file,line:line)
        let projected = try XCTUnwrap(service["backup_missing_attachment_attention"] as? JSON,file:file,line:line)
        XCTAssertEqual(projected["failure_id"] as? String,command,file:file,line:line)
        XCTAssertEqual(projected["relative_path"] as? String,relative,file:file,line:line)
        for (key,value) in expected {XCTAssertEqual(projected[key] as? String,value,key,file:file,line:line)}
    }

    private func assertSettledBackup(_ fixture: StorageFixture, projectID: String, family: String,
                                     recordID: String, relative: String, authority: String,
                                     bytes: Data, expectedSize: Int?, includeGlobal: Bool = false,
                                     file: StaticString = #filePath, line: UInt = #line) throws {
        var census: JSON = ["project_id":projectID]
        if includeGlobal {census["include_global"] = true}
        let before = try XCTUnwrap(fixture.call("storage_missing_list",census)["data"] as? JSON,file:file,line:line)
        let issue = try XCTUnwrap((before["files"] as? [JSON])?.first {
            $0["family"] as? String == family && $0["record_id"] as? String == recordID
        },file:file,line:line)
        XCTAssertEqual(issue["relative_path"] as? String,relative,file:file,line:line)
        XCTAssertEqual(issue["state"] as? String,"unsettled",file:file,line:line)

        var selection: JSON = ["project_id":projectID,"family":family,"record_id":recordID,"relative_path":relative]
        if let revision = issue["revision"] as? Int {selection["expected_revision"] = revision}
        let settled = try XCTUnwrap(fixture.call("storage_missing_settle",selection)["data"] as? JSON,file:file,line:line)
        let loss = try XCTUnwrap(settled["loss"] as? JSON,file:file,line:line)
        XCTAssertEqual(loss["last_known_sha256"] as? String,ChecklistCore.hash(bytes),file:file,line:line)
        XCTAssertEqual((loss["last_known_size"] as? NSNumber)?.intValue,expectedSize,file:file,line:line)
        XCTAssertEqual(loss["relative_path"] as? String,relative,file:file,line:line)
        XCTAssertEqual(settled["state"] as? String,"settled",file:file,line:line)
        let after = try XCTUnwrap(fixture.call("storage_missing_list",census)["data"] as? JSON,file:file,line:line)
        XCTAssertEqual(after["unsettled_count"] as? Int,0,file:file,line:line)
        XCTAssertEqual((after["files"] as? [JSON])?.first { $0["relative_path"] as? String == relative }?["state"] as? String,
                       "settled",file:file,line:line)

        let destination = fixture.base.appendingPathComponent("settled-file-backup")
        let backup = try XCTUnwrap(fixture.call("backup_create",["path":destination.path])["data"] as? JSON,file:file,line:line)
        XCTAssertEqual(backup["status"] as? String,"complete",file:file,line:line)
        let preview = try XCTUnwrap(fixture.call("restore_preview",["path":destination.path])["data"] as? JSON,file:file,line:line)
        XCTAssertEqual(preview["state"] as? String,"complete",file:file,line:line)
        let unavailable = try XCTUnwrap(preview["unavailable"] as? [JSON],file:file,line:line)
        XCTAssertTrue(unavailable.contains {
            $0["authority"] as? String == authority && $0["reason"] as? String == "managed_file_loss"
        },file:file,line:line)
    }

    private func missingCapture(embedded: Bool) throws {
        let fixture = try StorageFixture(open:true,fast:true)
        let project = try fixture.project(), task = try fixture.task(project)
        let projectID = try XCTUnwrap(project["id"] as? String), taskID = try XCTUnwrap(task["id"] as? String)
        let captureID = UUID().uuidString.lowercased(), manifestID = UUID().uuidString.lowercased()
        let captureRoot = "source-captures/project-" + ChecklistCore.hash(Data(projectID.utf8)) + "/" + captureID + "/source"
        try FileManager.default.createDirectory(at:fixture.root.appendingPathComponent(captureRoot),withIntermediateDirectories:true)
        let bytes = Data("Owned capture fixture".utf8)
        let capture: JSON = [
            "id":captureID,"project_id":projectID,"task_id":taskID,"revision":1,"snapshot_path":captureRoot,
            "files":[["path":"readme.md","kind":"file","sha256":ChecklistCore.hash(bytes),"size":bytes.count]],
        ]
        let router = try XCTUnwrap(fixture.router)
        try router.dbQueue.write { db in
            if embedded {
                let evidence: JSON = ["kind":"source","source_capture":capture]
                try router.save(db,["id":manifestID,"project_id":projectID,"task_id":taskID,"revision":1,
                                    "evidence":evidence,"digest":ChecklistCore.hash(Data((try jsonString(evidence)).utf8))],type:"manifest")
            } else {
                try router.save(db,capture,type:"source_capture")
            }
        }
        var expected = [
            "family":"source_capture","record_id":captureID,"source_capture_id":captureID,
            "project_id":projectID,"project_name":"Storage fixture","task_id":taskID,
            "ticket_key":try XCTUnwrap(task["key"] as? String),
        ]
        if embedded {expected["manifest_id"] = manifestID}
        try assertNamedRefusal(fixture,relative:captureRoot + "/readme.md",expected:expected)
    }

    func testMissingCanonicalCaptureNamesProjectAndTicket() throws {
        try missingCapture(embedded:false)
    }

    func testMissingEmbeddedCaptureNamesManifestProjectAndTicket() throws {
        try missingCapture(embedded:true)
    }

    func testMissingExecutionLogNamesProjectAndTicket() throws {
        let fixture = try StorageFixture(open:true,fast:true)
        let project = try fixture.project(), task = try fixture.task(project)
        let projectID = try XCTUnwrap(project["id"] as? String), taskID = try XCTUnwrap(task["id"] as? String)
        let executionID = UUID().uuidString.lowercased(), bytes = Data("Managed output".utf8)
        let outputDirectory = "source-executions/" + executionID
        try FileManager.default.createDirectory(at:fixture.root.appendingPathComponent(outputDirectory),withIntermediateDirectories:true)
        let relative = outputDirectory + "/output.log", router = try XCTUnwrap(fixture.router)
        try router.dbQueue.write { db in
            try router.save(db,["id":executionID,"project_id":projectID,"task_id":taskID,"revision":1,"state":"completed",
                                "output_path":relative,"output_sha256":ChecklistCore.hash(bytes)],type:"source_execution")
        }
        try assertNamedRefusal(fixture,relative:relative,expected:[
            "family":"source_execution_output","record_id":executionID,"source_execution_id":executionID,
            "project_id":projectID,"project_name":"Storage fixture","task_id":taskID,
            "ticket_key":try XCTUnwrap(task["key"] as? String),
        ])
        try assertSettledBackup(fixture,projectID:projectID,family:"source_execution_output",recordID:executionID,
            relative:relative,authority:"source_execution:" + executionID + ":output",bytes:bytes,expectedSize:nil)
    }

    func testMissingProjectIconNamesProject() throws {
        let fixture = try StorageFixture(open:true,fast:true)
        let project = try fixture.project(), router = try XCTUnwrap(fixture.router)
        let projectID = try XCTUnwrap(project["id"] as? String)
        let iconID = UUID().uuidString.lowercased(), bytes = Data("Canonical icon bytes".utf8)
        let parent = "icons/project-" + ChecklistCore.hash(Data(projectID.utf8)), relative = parent + "/" + iconID + ".png"
        try FileManager.default.createDirectory(at:fixture.root.appendingPathComponent(parent),withIntermediateDirectories:true)
        try router.dbQueue.write { db in
            var value = router.revised(try router.record(db,projectID,type:"project"))
            value["icon_path"] = relative
            value["icon_asset"] = ["id":iconID,"sha256":ChecklistCore.hash(bytes)]
            try router.save(db,value,type:"project")
        }
        try assertNamedRefusal(fixture,relative:relative,expected:[
            "family":"project_icon","record_id":projectID,
            "project_id":projectID,"project_name":"Storage fixture",
        ])
        try assertSettledBackup(fixture,projectID:projectID,family:"project_icon",recordID:projectID,
            relative:relative,authority:"project:" + projectID + ":icon",bytes:bytes,expectedSize:nil)
    }

    func testMissingFinalizedImportNamesItsReceiptAndTicket() throws {
        let fixture = try StorageFixture(open:true,fast:true)
        let project = try fixture.project(), task = try fixture.task(project)
        let projectID = try XCTUnwrap(project["id"] as? String), taskID = try XCTUnwrap(task["id"] as? String)
        let jobID = UUID().uuidString.lowercased(), attachmentID = UUID().uuidString.lowercased()
        let parent = "objects/project-" + ChecklistCore.hash(Data(projectID.utf8)), relative = parent + "/" + attachmentID
        try FileManager.default.createDirectory(at:fixture.root.appendingPathComponent(parent),withIntermediateDirectories:true)
        try FileManager.default.createDirectory(at:fixture.root.appendingPathComponent("staging/attachment-imports/" + jobID),
                                                withIntermediateDirectories:true)
        let bytes = Data("Canonical import bytes".utf8)
        let object: JSON = ["final":relative,"stage":"staging/attachment-imports/" + jobID + "/original",
                            "representation":"original","size":bytes.count,"sha256":ChecklistCore.hash(bytes)]
        let router = try XCTUnwrap(fixture.router)
        try router.dbQueue.write { db in
            try router.save(db,["id":jobID,"project_id":projectID,"task_id":taskID,"revision":1,"state":"finalized",
                                "kind":"attachment_import","attachment_id":attachmentID,"objects":[object]],type:"storage_job")
        }
        try assertNamedRefusal(fixture,relative:relative,expected:[
            "family":"finalized_attachment_import","record_id":jobID,"storage_job_id":jobID,"attachment_id":attachmentID,
            "project_id":projectID,"project_name":"Storage fixture","task_id":taskID,
            "ticket_key":try XCTUnwrap(task["key"] as? String),
        ])
        try assertSettledBackup(fixture,projectID:projectID,family:"finalized_attachment_import",recordID:jobID,
            relative:relative,authority:"storage_job:" + jobID + ":final:original",bytes:bytes,expectedSize:bytes.count)
    }

    func testOwnerSettlesMissingInstallationWideHistoricalCatalog() throws {
        let fixture = try StorageFixture(open:true,fast:true)
        let project = try fixture.project(), router = try XCTUnwrap(fixture.router)
        let projectID = try XCTUnwrap(project["id"] as? String), operation = UUID().uuidString.lowercased()
        let object: JSON = ["path":fixture.root.appendingPathComponent("objects/old/payload").path,
                            "sha256":ChecklistCore.hash(Data("Historical object".utf8)),"size":17]
        let raw = try jsonString(["format":1,"state":"complete","operation_id":operation,
                                  "manifest_sha256":String(repeating:"b",count:64),"objects":[object]])
        let prepared = try StorageBackupManifestIndex.prepareHistorical(root:fixture.root,raw:raw)
        let catalog = try XCTUnwrap(prepared["historical_catalog"] as? JSON)
        let relative = try XCTUnwrap(catalog["path"] as? String), recordID = "backup-historical-catalog:" + operation
        var receipt = jsonObject(raw)
        receipt.removeValue(forKey:"objects")
        receipt["format"] = 2
        receipt.merge(prepared) {_,value in value}
        try router.dbQueue.write { db in
            try db.execute(sql:"INSERT INTO metadata(key,value) VALUES (?,?),(?,?)",
                           arguments:["backup-generation:" + operation,try jsonString(receipt),recordID,try jsonString(catalog)])
        }
        let catalogFile = fixture.root.appendingPathComponent(relative)
        let bytes = Data(raw.utf8)
        XCTAssertEqual(try Data(contentsOf:catalogFile),bytes)
        try FileManager.default.moveItem(at:catalogFile,to:fixture.base.appendingPathComponent("retained-original-catalog"))
        let throughProject = try XCTUnwrap(fixture.call("storage_missing_list",["project_id":projectID])["data"] as? JSON)
        XCTAssertEqual(throughProject["unsettled_count"] as? Int,0)
        XCTAssertNil((throughProject["families"] as? JSON)?["historical_backup_catalog"])
        try assertNamedRefusal(fixture,relative:relative,expected:[
            "family":"historical_backup_catalog","record_id":recordID,"historical_catalog_id":recordID,
        ])
        try assertSettledBackup(fixture,projectID:projectID,family:"historical_backup_catalog",recordID:recordID,
            relative:relative,authority:"metadata:" + recordID + ":historical_catalog",bytes:bytes,expectedSize:bytes.count,includeGlobal:true)
    }
}
