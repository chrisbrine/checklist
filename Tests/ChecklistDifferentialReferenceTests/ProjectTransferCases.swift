import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class ProjectTransferCases: XCTestCase {
    func test3Hc() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3HC_RUN"] else {
            throw XCTSkip("Run with a disposable 3Hc fixture directory")
        }
        let root = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let fixture = try TransferReference(root)
        defer { try? fixture.router.closeStore() }
        let actual = try fixture.run()
        let expected = try TransferReference.document(root.appendingPathComponent("scenarios.json"))
        try JSONSerialization.data(withJSONObject: actual, options: [.sortedKeys])
            .write(to: root.appendingPathComponent("observed.json"), options: .withoutOverwriting)
        for key in expected.keys.sorted() {
            XCTAssertEqual(try jsonString(try XCTUnwrap(actual[key])), try jsonString(try XCTUnwrap(expected[key])), key)
        }
    }

    func testPortableFamiliesRoundTrip() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3HC_RUN"] else {
            throw XCTSkip("Run with a disposable 3Hc fixture directory")
        }
        let root = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let scenarios = try TransferReference.document(root.appendingPathComponent("portable.json"))
        let source = try Data(contentsOf: root.appendingPathComponent("source/project.json"))
        let origin = try makeFixture(root.appendingPathComponent("fidelity-origin"), source)
        defer { try? origin.router.closeStore() }
        let portable = try origin.portableFamilies(scenarios)
        try JSONSerialization.data(withJSONObject: portable.observation, options: [.sortedKeys])
            .write(to: root.appendingPathComponent("portable-observed.json"), options: .withoutOverwriting)
        XCTAssertEqual(try jsonString(portable.observation), try jsonString(scenarios))

        let destination = try makeFixture(root.appendingPathComponent("fidelity-destination"), portable.bytes)
        defer { try? destination.router.closeStore() }
        try destination.verifyPortableArchive(portable.rows)
    }

    private func makeFixture(_ root: URL, _ bytes: Data) throws -> TransferReference {
        let source = root.appendingPathComponent("source", isDirectory: true)
        try FileManager.default.createDirectory(at: source, withIntermediateDirectories: true)
        try bytes.write(to: source.appendingPathComponent("project.json"), options: .withoutOverwriting)
        return try TransferReference(root)
    }
}

private final class TransferReference {
    let router: CommandRouter
    let owner = Caller(role: "owner", installation: "synthetic-transfer", projectIDs: [])
    let project: String
    let workspace: URL
    let source: URL
    let sourceFile: URL
    let original: Data
    let export: URL

    init(_ root: URL) throws {
        workspace = root.appendingPathComponent("workspace", isDirectory: true)
        source = root.appendingPathComponent("source", isDirectory: true)
        sourceFile = source.appendingPathComponent("project.json")
        export = root.appendingPathComponent("portable", isDirectory: true)
        original = try Data(contentsOf: sourceFile)
        try FileManager.default.createDirectory(at: workspace, withIntermediateDirectories: false)
        let store = root.appendingPathComponent("store", isDirectory: true)
        try FileManager.default.createDirectory(at: store, withIntermediateDirectories: false)
        router = try CommandRouter(root: store)
        router.configureCommandOperations(on: DispatchQueue(label: "checklist.transfer.fixture"))
        let result = try router.handle(method: "project_create", params: [
            "name": "Synthetic destination", "key_prefix": "DEST", "root_path": workspace.path, "command_id": uuid()
        ], caller: owner)
        project = try XCTUnwrap((result["data"] as? JSON)?["id"] as? String)
        let current = try projectRecord()
        var policy = try XCTUnwrap(current["policy"] as? JSON)
        policy["agent_rule_changes"] = "owner_only"
        _ = try command("project_settings_save", [
            "expected_revision": current["revision"]!, "policy": policy, "reason": "Synthetic local switch"
        ])
        XCTAssertEqual((try projectRecord()["policy"] as? JSON)?["agent_rule_changes"] as? String, "owner_only")
    }

    static func document(_ url: URL) throws -> JSON {
        try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? JSON)
    }

    func portableFamilies(_ expected: JSON) throws -> (observation: JSON, bytes: Data, rows: [String: JSON]) {
        let request = args("fidelity-source")
        _ = try command("import_commit", commit(request, command("import_preview", request)))
        let task = try router.dbQueue.read { db in
            try XCTUnwrap(router.records(db, type: "task", project: project).first?["id"] as? String)
        }
        let foreign = try XCTUnwrap(try router.handle(method: "project_create", params: [
            "name": "Other fixture project", "key_prefix": "SIDE", "command_id": uuid()
        ], caller: owner)["data"] as? JSON)
        let foreignID = try XCTUnwrap(foreign["id"] as? String)
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) {
                for (family, fields) in expected {
                    var row = try XCTUnwrap(fields as? JSON)
                    row["revision"] = 1
                    row["project_id"] = project
                    let type = family == "profiles" ? "profile" : family
                    switch family {
                    case "profiles":
                        row.removeValue(forKey: "project_id")
                    case "session":
                        row["project_id"] = foreignID
                        row["project_ids"] = [foreignID, project]
                        row["native_endpoint"] = "private-session-field"
                    case "task_session":
                        row["task_id"] = task
                        row["session_authorization_generation"] = "9"
                    case "triage_membership_interval", "triage_membership_exit":
                        row["task_id"] = task
                        row["triage_id"] = "portable-triage"
                    case "manifest":
                        row["task_id"] = task
                    default:
                        break
                    }
                    try router.save(db, row, type: type)
                }
                try router.save(db, ["id":"portable-owner","project_id":project,"revision":1,
                    "kind":"media_attachment_owner","owner_kind":"media_intake","state":"active"], type:"storage_job")
                try router.save(db, ["id":"nonportable-job","project_id":project,"revision":1,
                    "kind":"attachment_import","state":"prepared"], type:"storage_job")
                try router.save(db, ["id":"nonportable-hold","project_id":project,"revision":1,
                    "kind":"reader","state":"active"], type:"storage_hold")
                try router.save(db, ["id":"out-of-scope-profile","revision":1,
                    "display_name":"Out of scope"], type:"profile")
                try router.save(db, ["id":"out-of-scope-session","project_id":foreignID,"revision":1,
                    "project_ids":[foreignID],"profile_id":"out-of-scope-profile"], type:"session")
                return .commit
            }
        }
        _ = try command("export_project", ["path": export.path])
        let url = export.appendingPathComponent("project.json")
        let document = try Self.document(url)
        var observation: JSON = [:], rows: [String: JSON] = [:]
        for (family, fields) in expected {
            let fields = try XCTUnwrap(fields as? JSON)
            let row = try XCTUnwrap((document[family] as? [JSON])?.first {
                ($0["id"] as? String) == (fields["id"] as? String)
            }, family)
            rows[family] = row
            observation[family] = Dictionary(uniqueKeysWithValues: fields.keys.compactMap { key in
                row[key].map { (key, $0) }
            })
        }
        XCTAssertEqual(rows["session"]?["project_ids"] as? [String], [project])
        XCTAssertEqual((document["profiles"] as? [JSON])?.count, 1)
        XCTAssertEqual((document["session"] as? [JSON])?.count, 1)
        XCTAssertEqual((document["storage_job"] as? [JSON])?.count, 2)
        XCTAssertEqual((document["storage_hold"] as? [JSON])?.count, 1)
        let mediaCapture: JSON = ["format":1,"staging_bytes_included":false,"ownership":"committed_only",
            "uncommitted_import_job_ids":["portable-import"]]
        XCTAssertEqual(try jsonString(try XCTUnwrap(document["media_capture"] as? JSON)), try jsonString(mediaCapture))
        let bytes = try Data(contentsOf: url)
        let raw = String(decoding: bytes, as: UTF8.self)
        for marker in ["private-session-field","out-of-scope-session","out-of-scope-profile","nonportable-job","nonportable-hold"] {
            XCTAssertFalse(raw.contains(marker), marker)
        }
        return (observation, bytes, rows)
    }

    func verifyPortableArchive(_ sourceRows: [String: JSON]) throws {
        let request = args("fidelity-round-trip")
        let imported = try command("import_commit", commit(request, command("import_preview", request)))
        let receipt = try command("import_receipt_get", ["receipt_id":try XCTUnwrap(imported["receipt_id"])])
        _ = try command("export_project", ["path": export.path])
        let again = try Self.document(export.appendingPathComponent("project.json"))
        for (family, expected) in sourceRows {
            let id = try XCTUnwrap(expected["id"] as? String)
            for archived in [receipt["records"], again["import_record"]] {
                let row = try XCTUnwrap((archived as? [JSON])?.first {
                    $0["source_id"] as? String == id && $0["source_family"] as? String == family
                }, family)
                XCTAssertEqual(try jsonString(try XCTUnwrap(row["payload"] as? JSON)), try jsonString(expected), family)
            }
        }
        for family in ["task_session","profiles","triage_membership_exit","manifest","media_review_type","storage_hold","storage_job"] {
            XCTAssertEqual((again[family] as? [JSON])?.count, 0, family)
        }
    }

    func run() throws -> JSON {
        let request = args("synthetic-source")
        let preview = try command("import_preview", request)
        var changed = try Self.document(sourceFile)
        var projectFields = try XCTUnwrap(changed["project"] as? JSON)
        projectFields["brief"] = "Changed source after preview"
        changed["project"] = projectFields
        try write(changed)
        let staleSource = try refusal { try command("import_commit", commit(request, preview)) }

        let tasks = try XCTUnwrap(changed["task"] as? [JSON])
        changed["task"] = tasks + tasks
        try write(changed)
        let duplicate = try command("import_preview", request)
        XCTAssertEqual(try refusal { try command("import_commit", commit(request, duplicate)) }, "IMPORT_MAPPING_REQUIRED")
        XCTAssertEqual(try tasksCount(), 0)
        changed["task"] = tasks
        try original.write(to: sourceFile, options: .atomic)
        try changeDestination()
        let staleDestination = try refusal { try command("import_commit", commit(request, preview)) }
        let review: JSON = [
            "authority": preview["authority"]!, "task_count": (preview["counts"] as? JSON)?["task"] as Any,
            "source_reconciliation": contains(preview["diagnostics"], "code", "historical_work_requires_reconciliation"),
            "missing_file": contains(preview["files"], "availability", "unavailable_or_pruned"),
            "duplicate_blocked": (duplicate["blockers"] as? [String])?.contains(where: {
                $0.hasPrefix("duplicate_source_identity:task:")
            }) == true,
            "stale_source_refused": staleSource == "IMPORT_PREVIEW_CHANGED",
            "stale_destination_refused": staleDestination == "IMPORT_PREVIEW_CHANGED"
        ]

        let reviewed = try command("import_preview", request)
        let commitArgs = try commit(request, reviewed)
        let originalID = uuid()
        let imported = try command("import_commit", commitArgs, id: originalID)
        let receiptID = try XCTUnwrap(imported["receipt_id"] as? String)
        let moved = source.appendingPathComponent("withdrawn.json")
        try FileManager.default.moveItem(at: sourceFile, to: moved)
        let replay = try command("import_commit", commitArgs, id: originalID)
        try FileManager.default.moveItem(at: moved, to: sourceFile)
        let sourceReplay = try command("import_commit", commitArgs)
        try write(changed)
        let conflict = try refusal { try command("import_commit", commitArgs) }
        try original.write(to: sourceFile, options: .atomic)
        let idempotency: JSON = [
            "original_command_replayed": replay["receipt_id"] as? String == receiptID,
            "source_replayed": sourceReplay["source_replayed"] as? Bool == true && sourceReplay["receipt_id"] as? String == receiptID,
            "changed_namespace_refused": conflict == "IMPORT_SOURCE_CONFLICT",
            "one_ticket": try tasksCount() == 1
        ]

        let receipt = try command("import_receipt_get", ["receipt_id": receiptID])
        _ = try command("export_project", ["path": export.path])
        let portableURL = export.appendingPathComponent("project.json")
        let portable = try Self.document(portableURL)
        let rawExport = try String(contentsOf: portableURL, encoding: .utf8)
        let local = try projectRecord()
        let noAuthority = try router.dbQueue.read { db in
            let liveTypes = ["attempt", "session", "triage_orchestration", "backup_retention_confirmation"]
            let excluded = try liveTypes.allSatisfy { try router.records(db, type: $0, project: project).isEmpty }
            let task = try XCTUnwrap(router.records(db, type: "task", project: project).first)
            let request = try router.records(db, type: "request", project: project)
            return excluded && request.isEmpty && task["assigned_session_id"] == nil && task["active_attempt_id"] == nil
        }
        let history: JSON = [
            "owner_attribution": contains(receipt,"actor","original-owner") && contains(receipt,"origin","human_ui"),
            "distinct_event_identities": contains(receipt["records"],"source_id","source-event-1")
                && contains(receipt["records"],"source_id","source-event-2"),
            "reexport_has_history": contains(portable["import_record"],"actor","original-owner")
                && contains(portable["import_record"],"id","source-key"),
            "reexport_strips_capabilities": ["synthetic-claim-marker","synthetic-access-marker","synthetic-route-marker"]
                .allSatisfy { !rawExport.contains($0) },
            "destination_authority_unchanged": (local["policy"] as? JSON)?["agent_rule_changes"] as? String == "owner_only"
                && local["root_path"] as? String == workspace.path,
            "no_active_claim_or_consent": noAuthority
        ]

        let removed = try command("import_rollback", ["receipt_id": receiptID, "expected_revision": receipt["revision"]!])
        let retained = try command("import_receipt_get", ["receipt_id": receiptID])
        let remaining = try tasksCount()
        let reserved = try refusal { try command("import_commit", commitArgs) }
        let other = args("another-import")
        let otherPreview = try command("import_preview", other)
        let second = try command("import_commit", commit(other, otherPreview))
        try changeDestination()
        let later = try refusal {
            try command("import_rollback", ["receipt_id": second["receipt_id"]!, "expected_revision": 1])
        }
        let surviving = try tasksCount()
        let rollback: JSON = [
            "untouched_removed": removed["preserved_managed_bytes"] as? Bool == true && remaining == 0,
            "receipt_retained": retained["state"] as? String == "rolled_back" && retained["revision"] as? Int == 2,
            "namespace_retained": reserved == "IMPORT_SOURCE_CONFLICT",
            "later_work_refused": later == "IMPORT_ROLLBACK_CHANGED" && surviving == 1
        ]
        return ["review": review, "idempotency": idempotency, "history": history, "rollback": rollback]
    }

    private func args(_ namespace: String) -> JSON {
        ["path": source.path, "source_format": "checklist-project/1", "source_namespace": namespace]
    }

    private func commit(_ args: JSON, _ preview: JSON) throws -> JSON {
        var input = args
        input["expected_revision"] = try XCTUnwrap(preview["destination_revision"])
        input["preview_digest"] = try XCTUnwrap(preview["preview_digest"])
        return input
    }

    private func projectRecord() throws -> JSON {
        try router.dbQueue.read { try router.record($0, project, type: "project") }
    }

    private func tasksCount() throws -> Int {
        try router.dbQueue.read { try router.records($0, type: "task", project: project).count }
    }

    private func changeDestination() throws {
        // This retained row changes the destination digest at the same project revision.
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) {
                try router.save(db, ["id": uuid(), "project_id": project, "revision": 1, "state": "released",
                                     "kind": "reader"], type: "storage_hold")
                return .commit
            }
        }
    }

    private func write(_ source: JSON) throws {
        try JSONSerialization.data(withJSONObject: source, options: [.sortedKeys])
            .write(to: sourceFile, options: .atomic)
    }

    private func refusal(_ apply: () throws -> JSON) throws -> String {
        do { _ = try apply() }
        catch let failure as CoreError { return failure.code }
        XCTFail("Expected transfer to refuse")
        return "UNEXPECTED_SUCCESS"
    }

    private func command(_ method: String, _ args: JSON, id: String = uuid()) throws -> JSON {
        var input = args
        input["project_id"] = project
        if !CommandRouter.readMethods.contains(method) { input["command_id"] = id }
        var reply = try router.handle(method: method, params: input, caller: owner)
        if reply["command_outcome"] as? String == "accepted" {
            let accepted = try XCTUnwrap(reply["data"] as? JSON)
            let operation = try XCTUnwrap(accepted["operation_id"] as? String)
            let deadline = ProcessInfo.processInfo.systemUptime + 20
            while ProcessInfo.processInfo.systemUptime < deadline {
                let reply = try router.handle(method: "operation_get", params: [
                    "project_id": project, "operation_id": operation
                ], caller: owner)
                let status = try XCTUnwrap(reply["data"] as? JSON)
                if status["state"] as? String == "succeeded" {
                    return try Self.data(XCTUnwrap(status["result"] as? JSON))
                }
                if status["state"] as? String == "failed" {
                    throw Self.failure(try XCTUnwrap(status["error"] as? JSON))
                }
                Thread.sleep(forTimeInterval: 0.005)
            }
            reply = ["error": ["code": "FIXTURE_TIMEOUT", "message": "The transfer operation did not finish."]]
        }
        return try Self.data(reply)
    }

    private static func data(_ reply: JSON) throws -> JSON {
        if let error = reply["error"] as? JSON { throw failure(error) }
        return try XCTUnwrap(reply["data"] as? JSON)
    }

    private static func failure(_ error: JSON) -> CoreError {
        CoreError(error["code"] as? String ?? "UNKNOWN", error["message"] as? String ?? "")
    }

    private func contains(_ value: Any?, _ key: String, _ expected: String) -> Bool {
        if let fields = value as? JSON {
            return fields[key] as? String == expected || fields.values.contains { contains($0, key, expected) }
        }
        return (value as? [Any])?.contains { contains($0, key, expected) } == true
    }
}
