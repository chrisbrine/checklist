import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class ManagedFileLossBackupTests: XCTestCase {
    func testCaptureLossCoversStandaloneAndEmbeddedEvidenceThroughVerifyAndRestore() throws {
        let fixture = try StorageFixture()
        let project = try fixture.project(), task = try fixture.task(project)
        let projectID = try XCTUnwrap(project["id"] as? String)
        let taskID = try XCTUnwrap(task["id"] as? String)
        let captureID = UUID().uuidString.lowercased(), manifestID = UUID().uuidString.lowercased()
        let prefix = "source-captures/" + projectID + "/" + captureID + "/source/"
        let missing = prefix + "docs/evidence.md", alias = prefix + "docs/alias.md", retained = prefix + "retained.txt"
        let target = "evidence.md", bytes = Data("original source evidence".utf8), keptBytes = Data("another file".utf8)
        let digest = StorageObjectFiles.sha(bytes)
        let files = try StorageObjectFiles(root:fixture.root)
        try files.writeNew(missing,bytes:bytes)
        try files.writeLink(alias,target:target)
        try files.writeNew(retained,bytes:keptBytes)
        let capture: JSON = ["id":captureID,"project_id":projectID,"task_id":taskID,"revision":1,
            "snapshot_path":String(prefix.dropLast()),"files":[
                ["path":"docs/evidence.md","kind":"file","sha256":digest,"size":bytes.count],
                ["path":"docs/alias.md","kind":"symlink","sha256":StorageObjectFiles.sha(Data(target.utf8)),"target":target],
                ["path":"retained.txt","kind":"file","sha256":StorageObjectFiles.sha(keptBytes),"size":keptBytes.count]]]
        let manifest: JSON = ["id":manifestID,"project_id":projectID,"task_id":taskID,"revision":1,
                              "evidence":["source_capture":capture]]
        let router = try XCTUnwrap(fixture.router)
        try router.dbQueue.write {db in
            try router.save(db,capture,type:"source_capture")
            try router.save(db,manifest,type:"manifest")
        }
        func data(_ method: String, _ input: JSON, command: String = UUID().uuidString.lowercased()) throws -> JSON {
            let reply = try fixture.call(method,input,command:command)
            return try XCTUnwrap(reply["data"] as? JSON)
        }
        func backupPath(_ name: String) -> URL {fixture.base.appendingPathComponent(name)}
        func expectRefusal(_ path: String, name: String) {
            XCTAssertThrowsError(try data("backup_create",["path":backupPath(name).path])) {
                let error = $0 as? CoreError
                XCTAssertEqual(error?.code,"BACKUP_IO_ERROR")
                XCTAssertEqual(error?.details["relative_path"] as? String,path)
                XCTAssertEqual(error?.details["project_id"] as? String,projectID)
                XCTAssertEqual(error?.details["task_id"] as? String,taskID)
                XCTAssertEqual(error?.details["source_capture_id"] as? String,captureID)
                XCTAssertEqual(error?.details["family"] as? String,"source_capture")
            }
        }
        let earlier = backupPath("available-capture")
        XCTAssertEqual(try data("backup_create",["path":earlier.path])["status"] as? String,"complete")
        let savedOriginal = fixture.base.appendingPathComponent("saved-source")
        try FileManager.default.moveItem(at:fixture.root.appendingPathComponent(missing),to:savedOriginal)
        expectRefusal(missing,name:"before-settlement")

        let report = try data("storage_missing_list",["project_id":projectID,"limit":1])
        let issue = try XCTUnwrap((report["files"] as? [JSON])?.first)
        XCTAssertEqual(report["unsettled_count"] as? Int,1)
        XCTAssertEqual(issue["family"] as? String,"source_capture")
        XCTAssertEqual(issue["relative_path"] as? String,missing)
        let command = UUID().uuidString.lowercased()
        let selection: JSON = ["project_id":projectID,"family":"source_capture","record_id":captureID,
                               "relative_path":missing,"expected_revision":1]
        let settled = try data("storage_missing_settle",selection,command:command)
        XCTAssertEqual(try jsonString(data("storage_missing_settle",selection,command:command)),try jsonString(settled))
        let loss = (settled["loss"] as? JSON) ?? settled
        XCTAssertEqual(loss["last_known_sha256"] as? String,digest)
        XCTAssertEqual((loss["last_known_size"] as? NSNumber)?.intValue,bytes.count)
        XCTAssertEqual(loss["capture_state"] as? String,"incomplete")
        XCTAssertEqual(try data("storage_missing_list",["project_id":projectID])["unsettled_count"] as? Int,0)

        // A settled target does not waive a separate missing alias.
        let savedLink = fixture.base.appendingPathComponent("saved-link")
        try FileManager.default.moveItem(at:fixture.root.appendingPathComponent(alias),to:savedLink)
        expectRefusal(alias,name:"unsettled-alias")
        var aliasSelection = selection
        aliasSelection["relative_path"] = alias
        XCTAssertEqual((try data("storage_missing_settle",aliasSelection)["loss"] as? JSON)?["kind"] as? String,"symlink")
        try FileManager.default.moveItem(at:savedLink,to:fixture.root.appendingPathComponent(alias))
        let backed = backupPath("settled-capture")
        XCTAssertEqual(try data("backup_create",["path":backed.path])["status"] as? String,"complete")
        let manifestData = try Data(contentsOf:backed.appendingPathComponent("manifest.json"))
        let decoded = try JSONDecoder().decode(StorageSnapshotManifest.self,from:manifestData)
        XCTAssertEqual(decoded.managedLossProtocol,1,"Verification must use the strict missing-file policy for a new compact snapshot.")
        let preview = try data("restore_preview",["path":backed.path])
        XCTAssertEqual(preview["state"] as? String,"complete")
        let omitted = try XCTUnwrap(preview["unavailable"] as? [JSON])
        XCTAssertEqual(omitted.filter {$0["reason"] as? String == "managed_file_loss"}.count,2)
        XCTAssertTrue(omitted.allSatisfy { !($0["authority"] as? String ?? "").hasSuffix("docs/alias.md") })
        XCTAssertEqual(try StorageObjectFiles(root:backed).linkTarget("managed/" + alias),target)
        XCTAssertEqual(try data("restore_preview",["path":earlier.path])["state"] as? String,"complete")
        let restored = try data("restore_create",["path":backed.path,"manifest_sha256":try XCTUnwrap(preview["manifest_sha256"])])
        let restoredRoot = URL(fileURLWithPath:try XCTUnwrap(restored["path"] as? String))
        XCTAssertEqual(try Data(contentsOf:restoredRoot.appendingPathComponent(retained)),keptBytes)
        let restoredFiles = try StorageObjectFiles(root:restoredRoot)
        XCTAssertFalse(try restoredFiles.regularFileExists(missing))
        XCTAssertTrue(try restoredFiles.symbolicLinkExists(alias))
        XCTAssertEqual(try restoredFiles.linkTarget(alias),target)
        let lease = try StorageServiceLease(root:restoredRoot)
        let copy = try CommandRouter(root:restoredRoot,serviceLease:lease)
        defer {try? copy.closeStore()}
        let again = try copy.handle(method:"backup_create",params:[
            "path":backupPath("restored-capture-backup").path,"command_id":UUID().uuidString.lowercased()
        ],caller:fixture.owner)
        XCTAssertEqual((again["data"] as? JSON)?["status"] as? String,"complete")
        let unchanged = try router.dbQueue.read {db in
            try (
                jsonString(router.record(db,captureID,type:"source_capture")),
                jsonString(router.record(db,manifestID,type:"manifest"))
            )
        }
        XCTAssertEqual(unchanged.0,try jsonString(capture))
        XCTAssertEqual(unchanged.1,try jsonString(manifest))
    }

    func testLegacyAlreadyMissingOutcomeCannotWaiveUnrecordedLossInNewBackup() throws {
        let fixture = try StorageFixture()
        let project = try fixture.project(), task = try fixture.task(project)
        let pid = try XCTUnwrap(project["id"] as? String), tid = try XCTUnwrap(task["id"] as? String)
        let cid = UUID().uuidString.lowercased(), jobID = UUID().uuidString.lowercased()
        let prefix = "source-captures/" + pid + "/" + cid + "/source"
        let path = prefix + "/lost.txt", digest = StorageObjectFiles.sha(Data("lost".utf8))
        let router = try XCTUnwrap(fixture.router)
        try router.dbQueue.write {db in
            try router.save(db,["id":cid,"project_id":pid,"task_id":tid,"revision":1,
                "snapshot_path":prefix,"files":[["path":"lost.txt","kind":"file","sha256":digest,"size":4]]],type:"source_capture")
            try router.save(db,["id":jobID,"project_id":pid,"task_id":tid,"revision":1,"kind":CommandRouter.ticketObjectDeletionKind,
                "cause":"done_evidence","state":"complete","objects":[
                    ["relative_path":path,"kind":"file","sha256":digest,"size":4,"state":"already_missing"]]],type:"storage_job")
        }
        let legacy = try router.dbQueue.read {db in
            try StorageSnapshotAuthority.inventory(db,root:fixture.root,budget:.production(),
                permitLegacyUnknownAbsence:true,retainedExists:{_ in false})
        }
        XCTAssertTrue(legacy.unavailable.contains {$0.reason == "evidence_cleaned"})
        let result = try XCTUnwrap(fixture.call("storage_missing_list",["project_id":pid])["data"] as? JSON)
        XCTAssertEqual(result["unsettled_count"] as? Int,1)
        XCTAssertThrowsError(try fixture.call("backup_create",["path":fixture.base.appendingPathComponent("needs-settlement").path])) {
            let error = $0 as? CoreError
            XCTAssertEqual(error?.code,"BACKUP_IO_ERROR")
            XCTAssertEqual(error?.details["relative_path"] as? String,path)
        }
    }
}
