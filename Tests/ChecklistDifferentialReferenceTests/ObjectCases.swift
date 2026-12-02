import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class ObjectCases: XCTestCase {
    func testManagedRange() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_4A_RUN"] else {
            throw XCTSkip("Run with a disposable 4A reference directory")
        }
        let run = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let input = try Data(contentsOf: run.appendingPathComponent("managed-range.json"))
        let fixture = try XCTUnwrap(JSONSerialization.jsonObject(with: input) as? JSON)
        let workspace = run.appendingPathComponent("workspace", isDirectory: true)
        try FileManager.default.createDirectory(at: workspace, withIntermediateDirectories: false)
        let source = workspace.appendingPathComponent("fixture.txt")
        try Data(try XCTUnwrap(fixture["body"] as? String).utf8).write(to: source)
        let router = try CommandRouter(root: run.appendingPathComponent("store", isDirectory: true))
        defer { try? router.closeStore() }

        let owner = Caller(role: "owner", installation: "test-owner", projectIDs: [])
        func call(_ method: String, _ params: JSON, _ caller: Caller) throws -> JSON {
            var input = params
            if !CommandRouter.readMethods.contains(method) {
                input["command_id"] = uuid()
            }
            let reply = try router.handle(method: method, params: input, caller: caller)
            return try XCTUnwrap(reply["data"] as? JSON)
        }
        let project = try call("project_create", [
            "name": "4A fixture", "key_prefix": "OB", "root_path": workspace.path,
        ], owner)
        let projectID = try XCTUnwrap(project["id"] as? String)
        let epic = try call("epic_create", ["project_id": projectID, "name": "Files"], owner)
        let ticket = try call("task_create", [
            "project_id": projectID, "epic_id": try XCTUnwrap(epic["id"]), "title": "Managed attachment",
        ], owner)
        let attachment = try call("attachment_add", [
            "project_id": projectID, "task_id": try XCTUnwrap(ticket["id"]), "path": source.path,
        ], owner)
        let attachmentID = try XCTUnwrap(attachment["id"] as? String)
        let sessionID = uuid()
        _ = try call("session_register", [
            "project_id": projectID, "session_id": sessionID, "label": "4A Reader",
            "provider": "codex", "role": "worker", "installation": "4A-fixture-reader",
            "workspace": workspace.path,
        ], owner)
        let worker = Caller(role: "worker", installation: "4A-fixture-reader",
                            projectIDs: [projectID], sessionID: sessionID, workspace: workspace.path)

        let read: JSON = [
            "project_id": projectID, "attachment_id": attachmentID, "representation": "original",
            "offset": try XCTUnwrap(fixture["offset"]), "length": try XCTUnwrap(fixture["length"]),
        ]
        let result = try call("attachment_read", read, worker)
        let content = try XCTUnwrap(Data(base64Encoded: try XCTUnwrap(result["content_base64"] as? String)))
        var observed: JSON = ["content": try XCTUnwrap(String(data: content, encoding: .utf8))]
        for field in ["size", "offset", "length", "eof", "sha256", "chunk_sha256"] {
            observed[field] = try XCTUnwrap(result[field])
        }
        XCTAssertNil(result["path"])
        XCTAssertNil(result["preview_path"])
        XCTAssertEqual(try jsonString(observed), try jsonString(try XCTUnwrap(fixture["expected"] as? JSON)))

        let original = try call("attachment_read", [
            "project_id": projectID, "attachment_id": attachmentID, "representation": "original",
        ], owner)
        let released = try call("attachment_read_release", [
            "project_id": projectID, "read_hold_id": try XCTUnwrap(original["read_hold_id"]),
        ], owner)
        XCTAssertEqual(released["state"] as? String, "released")

        try router.dbQueue.write { db in
            var record = try router.record(db, attachmentID, type: "attachment")
            record["availability"] = "original_cleaned"
            try router.save(db, record, type: "attachment")
        }
        var cleaned: String?
        XCTAssertThrowsError(try call("attachment_read", read, worker)) { error in
            cleaned = (error as? CoreError)?.code
            XCTAssertEqual(cleaned, fixture["cleaned_code"] as? String)
        }
        let trace: JSON = ["range": observed, "cleaned_code": try XCTUnwrap(cleaned), "hold_state": "released"]
        let encoded = try JSONSerialization.data(withJSONObject: trace, options: [.sortedKeys])
        try encoded.write(to: run.appendingPathComponent("4A-result.json"), options: .withoutOverwriting)
    }
}
