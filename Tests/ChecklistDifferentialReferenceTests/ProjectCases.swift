import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class ProjectCases: XCTestCase {
    func testJSONSelectionDistinguishesNullFromAbsence() {
        let data: JSON = ["null": NSNull(), "items": [["id": NSNull()], [:]]]
        XCTAssertTrue(select(data, "/null") is NSNull)
        XCTAssertNil(select(data, "/missing"))
        XCTAssertNil(select(data, "/items/*/id"))
    }

    func test3A() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3A_RUN"] else {
            throw XCTSkip("Run through the package 3A differential gate")
        }
        let run = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let suites = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: run.appendingPathComponent("3A.json"))) as? [JSON])
        var output: JSON = [:]
        for suite in suites {
            let name = try XCTUnwrap(suite["name"] as? String)
            let store = run.appendingPathComponent(name, isDirectory: true)
            try FileManager.default.createDirectory(at: store, withIntermediateDirectories: false)
            let router = try CommandRouter(root: store)
            router.configureCommandOperations(on: DispatchQueue(label: "checklist.3a.operations"))
            defer { try? router.closeStore() }
            output[name] = try ReferenceCase(router: router).run(try XCTUnwrap(suite["steps"] as? [JSON]), name: name)
        }
        let data = try JSONSerialization.data(withJSONObject: output, options: [.sortedKeys])
        try data.write(to: run.appendingPathComponent("3A-result.json"), options: .withoutOverwriting)
    }
}

private func select(_ value: Any, _ path: String) -> Any? {
    func descend(_ value: Any, _ parts: ArraySlice<Substring>) -> Any? {
        guard let field = parts.first else { return value }
        let rest = parts.dropFirst()
        if let array = value as? [Any] {
            if field == "*" {
                var selected: [Any] = []
                for entry in array {
                    guard let item = descend(entry, rest) else { return nil }
                    selected.append(item)
                }
                return selected
            }
            guard let index = Int(field), String(index) == field, array.indices.contains(index) else { return nil }
            return descend(array[index], rest)
        }
        let key = field.replacingOccurrences(of: "~1", with: "/").replacingOccurrences(of: "~0", with: "~")
        guard let entry = (value as? JSON)?[key] else { return nil }
        return descend(entry, rest)
    }
    if path.isEmpty { return value }
    guard path.first == "/" else { return nil }
    return descend(value, path.dropFirst().split(separator: "/", omittingEmptySubsequences: false)[...])
}

private final class ReferenceCase {
    let router: CommandRouter
    let owner = Caller(role: "owner", installation: "test-owner", projectIDs: [])
    var bindings: JSON = [:]
    var worker: Caller?

    init(router: CommandRouter) { self.router = router }

    func run(_ steps: [JSON], name: String) throws -> JSON {
        var results: JSON = [:]
        for step in steps {
            let id = try XCTUnwrap(step["id"] as? String)
            let method = try XCTUnwrap(step["method"] as? String)
            let args = try XCTUnwrap(try expand(step["parameters"] as Any) as? JSON)
            let result: JSON
            do {
                result = try method.hasPrefix("fixture_") ? fixture(method, args) : call(method, args, asWorker: step["caller"] as? String == "worker")
            } catch let error as CoreError {
                let expected = step["code"] as? String
                XCTAssertEqual(error.code, expected, "\(name)/\(id): \(error.message)")
                var failure: JSON = ["code":error.code]
                if let template = step["details"] {
                    XCTAssertEqual(try jsonString(error.details), try jsonString(expand(template)), "\(name)/\(id) details")
                    failure["details"] = try normalize(error.details, template: template)
                }
                results[id] = failure
                continue
            }
            XCTAssertNil(step["code"], "\(name)/\(id) unexpectedly succeeded")
            for (key, path) in step["bind"] as? [String:String] ?? [:] {
                XCTAssertNil(bindings[key])
                let value = try XCTUnwrap(select(result, path), "\(name)/\(id) missing \(path)")
                XCTAssertFalse(value is NSNull, "\(name)/\(id) null binding \(key)")
                bindings[key] = value
            }
            if let paths = step["compare"] as? [String] {
                results[id] = try paths.map { try XCTUnwrap(select(result, $0), "\(name)/\(id) missing \($0)") }
            }
            if let paths = step["observe"] as? [String] {
                let wanted = try expand(step["expect"] as Any)
                let values = try paths.map { try XCTUnwrap(select(result, $0), "\(name)/\(id) missing \($0)") }
                XCTAssertEqual(try jsonString(values), try jsonString(wanted), "\(name)/\(id)")
                // ID references are compared against the exact value observed
                // on this side, then rendered by their fixture name.
                results[id] = try normalize(values, template: step["expect"] as Any)
            }
            if let paths = step["absent"] as? [String] {
                for path in paths {
                    XCTAssertFalse(path.split(separator: "/").contains("*"), "Expected a literal JSON pointer")
                    XCTAssertNil(select(result, path), "\(name)/\(id) expected \(path) to be absent")
                }
            }
        }
        return results
    }

    private func normalize(_ value: Any, template: Any) throws -> Any {
        if let reference = template as? [String:String], let name = reference["$ref"] {
            XCTAssertEqual(try jsonString([value]), try jsonString([XCTUnwrap(bindings[name])]))
            return reference
        }
        if let actual = value as? [Any], let expected = template as? [Any] {
            return try zip(actual, expected).map { pair in try normalize(pair.0, template: pair.1) }
        }
        if let actual = value as? JSON, let expected = template as? JSON {
            return try actual.reduce(into: JSON()) { output, field in
                output[field.key] = try normalize(field.value, template: expected[field.key] ?? NSNull())
            }
        }
        return value
    }

    private func expand(_ value: Any) throws -> Any {
        if let object = value as? JSON {
            if object.count == 1, let name = object["$ref"] as? String { return try XCTUnwrap(bindings[name]) }
            var result: JSON = [:]
            for (key, value) in object {
                let name = key.hasPrefix("$key:") ? try XCTUnwrap(bindings[String(key.dropFirst(5))] as? String) : key
                result[name] = try expand(value)
            }
            return result
        }
        if let array = value as? [Any] { return try array.map(expand) }
        return value
    }

    private func call(_ method: String, _ args: JSON, asWorker: Bool = false) throws -> JSON {
        var args = args
        let command = args["command_id"] as? String ?? uuid()
        if method != "project_list" { args["command_id"] = command }
        let caller = asWorker ? try XCTUnwrap(worker) : owner
        var reply = try router.handle(method: method, params: args, caller: caller)
        if ["status_retire", "relation_import", "epic_delete"].contains(method) {
            XCTAssertEqual(reply["command_outcome"] as? String, "accepted")
            XCTAssertEqual(reply["command_id"] as? String, command)
            let acceptance = try XCTUnwrap(reply["data"] as? JSON)
            let operationID = try XCTUnwrap(acceptance["operation_id"] as? String)
            let replay = try router.handle(method: method, params: args, caller: caller)
            XCTAssertEqual((replay["data"] as? JSON)?["operation_id"] as? String, operationID)
            let deadline = ProcessInfo.processInfo.systemUptime + 45
            var read: JSON = ["operation_id":operationID]
            read["project_id"] = args["project_id"]
            while ProcessInfo.processInfo.systemUptime < deadline {
                let wire = try router.handle(method: "operation_get", params: read, caller: caller)
                let status = try XCTUnwrap(wire["data"] as? JSON)
                if status["state"] as? String == "succeeded" {
                    reply = try XCTUnwrap(status["result"] as? JSON)
                    break
                }
                if status["state"] as? String == "failed" {
                    throw Self.failure(try XCTUnwrap(status["error"] as? JSON))
                }
                Thread.sleep(forTimeInterval: 0.005)
            }
            guard reply["command_outcome"] as? String != "accepted" else {
                throw CoreError("FIXTURE_TIMEOUT", "Operation did not finish within 45 seconds.")
            }
        }
        if let error = reply["error"] as? JSON { throw Self.failure(error) }
        var result = try XCTUnwrap(reply["data"] as? JSON)
        result["command_id"] = reply["command_id"] ?? command
        return result
    }

    private static func failure(_ value: JSON) -> CoreError {
        CoreError(value["code"] as? String ?? "UNKNOWN", value["message"] as? String ?? "",
                  details: value["details"] as? JSON ?? [:])
    }

    private func fixture(_ method: String, _ args: JSON) throws -> JSON {
        let project = args["project_id"] as? String
        switch method {
        case "fixture_record":
            try router.dbQueue.write { db in
                try Self.record(db, args, project: project)
            }
        case "fixture_event":
            try router.dbQueue.writeWithoutTransaction { db in
                try router.withValidatedDomainTransaction(db) {
                    try router.event(db, caller: owner, project: project, entity: args["entity_id"] as? String,
                                     kind: try XCTUnwrap(args["kind"] as? String))
                    return .commit
                }
            }
        case "fixture_epic_revision":
            let id = try XCTUnwrap(args["epic_id"] as? String)
            let revision = try XCTUnwrap(args["revision"] as? Int)
            try router.dbQueue.write { db in
                try db.execute(sql: "UPDATE records SET revision=?,data=json_set(data,'$.revision',?) WHERE id=?",
                               arguments: [revision,revision,id])
            }
        case "fixture_order":
            try router.dbQueue.write { db in
                for (index, task) in try XCTUnwrap(args["task_ids"] as? [String]).enumerated() {
                    try db.execute(sql: "UPDATE records SET data=json_set(data,'$.order',?) WHERE id=?", arguments: [index,task])
                }
            }
        case "fixture_activate":
            let task = try XCTUnwrap(args["task_id"] as? String)
            try router.dbQueue.write { db in
                let status = try XCTUnwrap(String.fetchOne(db, sql: "SELECT id FROM records WHERE type='status' AND project_id=? AND json_extract(data,'$.category')='active'", arguments: [project]))
                try db.execute(sql: "UPDATE records SET data=json_set(data,'$.status_id',?) WHERE id=?", arguments: [status,task])
            }
        case "fixture_triage":
            let name = try XCTUnwrap(args["name"] as? String)
            let group = try call("triage_create", ["project_id":project as Any,"name":name,"purpose":args["purpose"] as Any])
            let id = try XCTUnwrap(group["id"] as? String)
            var revision = 1
            for task in try XCTUnwrap(args["task_ids"] as? [String]) {
                let updated = try call("group_membership", ["project_id":project as Any, "group_id":id,"task_id":task,"expected_revision":revision])
                revision = try XCTUnwrap(updated["revision"] as? Int)
            }
            return ["id":id]
        case "fixture_request":
            var request = args
            request["id"] = args["request_id"]
            request.removeValue(forKey: "request_id")
            if request["state"] as? String == "" { request.removeValue(forKey: "state") }
            request["revision"] = 1
            try router.dbQueue.write { db in
                try db.execute(sql: "INSERT INTO records(id,project_id,type,revision,data) VALUES(?,?,'request',1,?)",
                               arguments: [request["id"] as? String,project,try jsonString(request)])
            }
        case "fixture_relation_revision":
            return try router.dbQueue.read { db in
                try router.record(db, try XCTUnwrap(args["relation_id"] as? String), type:"relation")
            }
        case "fixture_project":
            return try router.dbQueue.read { db in
                try router.record(db, try XCTUnwrap(project), type:"project")
            }
        case "fixture_worker":
            let pid = try XCTUnwrap(project)
            let workspace = router.root.path
            let session = uuid()
            try router.dbQueue.write { db in
                try db.execute(sql:"UPDATE records SET data=json_set(data,'$.root_path',?) WHERE id=?",
                    arguments:[workspace,pid])
                let record: JSON = ["id":session,"project_id":pid,"label":"Worker fixture",
                    "role":"worker","provider":"codex","revision":1]
                try db.execute(sql:"INSERT INTO records(id,project_id,type,revision,data) VALUES(?,?,'session',1,?)",
                    arguments:[session,pid,try jsonString(record)])
            }
            worker = Caller(role:"worker",installation:"test-worker",projectIDs:[pid],sessionID:session,workspace:workspace)
        case "fixture_policy":
            try router.dbQueue.write { db in
                try db.execute(sql:"UPDATE records SET data=json_set(data,'$.policy',json(?)) WHERE id=?",
                    arguments:[try jsonString(try XCTUnwrap(args["policy"])),project])
            }
        case "fixture_epics":
            let count = try XCTUnwrap(args["count"] as? Int)
            let ids = (0..<count).map { _ in uuid() }
            try router.dbQueue.write { db in
                for (index, id) in ids.enumerated() {
                    let n = index + 1
                    let key = n == 1 ? "RD-COLLIDE" : (n == 2 ? "rd-collide" : "RD-G\(n)")
                    let row: JSON = ["id":id,"project_id":try XCTUnwrap(project),"key":key,"kind":"epic",
                        "name":"Fixture group \(n)","revision":1,"archived":false]
                    try db.execute(sql:"INSERT INTO records(id,project_id,type,revision,data) VALUES(?,?,'group',1,?)",
                        arguments:[id,project,try jsonString(row)])
                }
            }
            return ["ids":ids]
        case "fixture_epic_count":
            let result = try call("epic_list",args)
            return ["names":try XCTUnwrap(result["groups"] as? [JSON]).compactMap { $0["name"] }]
        case "fixture_import_replay":
            var input = try XCTUnwrap(args["import"] as? JSON)
            let command = uuid()
            input["command_id"] = command
            let first = try call("relation_import", input)
            let edge = try XCTUnwrap((first["relations"] as? [JSON])?.first)
            let alias = try XCTUnwrap((first["aliases"] as? [JSON])?.first)
            try router.dbQueue.read { db in
                let storedEdge = try router.record(db,try XCTUnwrap(edge["id"] as? String),type:"relation")
                let storedAlias = try router.record(db,try XCTUnwrap(alias["id"] as? String),type:"task_alias")
                XCTAssertEqual(storedEdge["created_at"] as? String, edge["created_at"] as? String)
                XCTAssertEqual(storedAlias["created_at"] as? String, alias["created_at"] as? String)
            }
            let replay = try call("relation_import",input)
            XCTAssertEqual(try jsonString(first),try jsonString(replay))
            return ["edge_timestamp":edge["created_at"] is String,"alias_timestamp":alias["created_at"] is String]
        case "fixture_guard":
            let task = args["task_id"] as? String
            let state = try XCTUnwrap(args["state"] as? String)
            let kind = try XCTUnwrap(args["kind"] as? String)
            try router.dbQueue.write { db in
                func fixtureRecord(_ type: String, _ id: String, extras: JSON = [:]) throws {
                    var record: JSON = ["id":id,"revision":1,"state":state]
                    record["project_id"] = project
                    record["task_id"] = task
                    record.merge(extras) { _, value in value }
                    try db.execute(sql:"INSERT INTO records(id,project_id,type,revision,data) VALUES(?,?,?,1,?) ON CONFLICT(id) DO UPDATE SET data=excluded.data",
                                   arguments:[id,project,type,try jsonString(record)])
                }
                func marker(_ field: String, value: String) throws {
                    if state == "active" {
                        try db.execute(sql:"UPDATE records SET data=json_set(data,?,?) WHERE id=?",arguments:["$."+field,value,task])
                    } else {
                        try db.execute(sql:"UPDATE records SET data=json_remove(data,?) WHERE id=?",arguments:["$."+field,task])
                    }
                }
                switch kind {
                case "attempt":
                    try fixtureRecord("attempt", "fixture-attempt")
                    try marker("active_attempt_id", value:"fixture-attempt")
                case "verification":
                    try marker("active_verification_request_id", value:"fixture-verification")
                case "request":
                    try fixtureRecord("request", "fixture-request")
                case "review":
                    try fixtureRecord("review_request", "fixture-review")
                case "triage":
                    let group = try XCTUnwrap(args["triage_id"] as? String)
                    try db.execute(sql:"UPDATE records SET data=json_set(data,'$.orchestration',json(?)) WHERE id=?",
                        arguments:[try jsonString(["session_id":"fixture-orchestrator","state":state]),group])
                case "source":
                    try fixtureRecord("source_execution", "fixture-source")
                case "attachment":
                    try fixtureRecord("attachment", "fixture-attachment", extras:["availability":state,"name":"fixture.bin"])
                default: XCTFail("Unknown guard fixture")
                }
            }
        case "fixture_scale":
            let count = try XCTUnwrap(args["count"] as? Int)
            let selection = args["selection"] as? Int ?? count
            let ids = (0..<count).map { _ in uuid() }
            try router.dbQueue.writeWithoutTransaction { db in
                try router.withValidatedDomainTransaction(db) {
                    for (index, id) in ids.enumerated() {
                        try router.save(db, ["id":id,"project_id":try XCTUnwrap(project),
                            "key":"SF-\(index+1)","revision":1,"epic_id":try XCTUnwrap(args["epic_id"]),
                            "status_id":try XCTUnwrap(args["status_id"]),"title":"Fixture ticket",
                            "brief":"Synthetic brief","kind":"work","readiness":"draft","priority":"normal",
                            "archived":false,"trashed":false,"created_at":now(),"updated_at":now()], type: "task")
                    }
                    return .commit
                }
            }
            let tasks = ids.prefix(selection).map { ["task_id":$0,"expected_revision":1] as JSON }
            let undo = ids.prefix(selection).map { ["task_id":$0,"expected_revision":2] as JSON }
            let rev = args["selection_revision"] as? Int ?? 1
            let revisions = Dictionary(uniqueKeysWithValues: ids.enumerated().map { ($0.element, $0.offset < selection ? rev : 1) })
            return ["ids":ids,"tasks":tasks,"undo":undo,"revisions":revisions]
        case "fixture_clock":
            return try router.dbQueue.read { db in
                ["head":try Int.fetchOne(db, sql: "SELECT COALESCE(MAX(seq),0) FROM events") ?? 0]
            }
        case "fixture_history":
            let ids = try XCTUnwrap(args["ids"] as? [String])
            let positions = Dictionary(uniqueKeysWithValues: ids.enumerated().map { ($0.element,$0.offset) })
            return try router.dbQueue.read { db in
                let rows = try Row.fetchAll(db, sql: "SELECT kind,entity_id,data FROM events WHERE project_id=? AND seq>? ORDER BY seq",
                    arguments: [project,args["after"] as? Int])
                let history: [[Any]] = rows.map { row in
                    let entity: String? = row["entity_id"]
                    var position: Any = NSNull()
                    if let entity {
                        if let index = positions[entity] { position = index }
                        else { XCTAssertEqual(entity, args["status_id"] as? String); position = -1 }
                    }
                    let payload = jsonObject(row["data"])
                    func matches(_ field: String, _ expected: String) -> Any {
                        guard let actual = payload[field] as? String else { return NSNull() }
                        return actual == args[expected] as? String
                    }
                    var reason: Any = payload["reason"] ?? NSNull()
                    if let original = args["original_command_id"] as? String, let text = reason as? String {
                        XCTAssertEqual(text, "Undo of bulk change \(original)")
                        reason = "Undo of the original command"
                    }
                    let kind: String = row["kind"]
                    return [kind,position,reason,matches("from_status_id","source_status_id"),
                        matches("to_status_id","target_status_id"),matches("command_id","command_id"),payload["affected_count"] ?? NSNull()]
                }
                return ["rows":history]
            }
        case "fixture_concurrent":
            return try concurrent(project: try XCTUnwrap(project), epic: try XCTUnwrap(args["epic_id"] as? String))
        default:
            throw CoreError("INVALID_FIXTURE", method)
        }
        return [:]
    }

    private static func record(_ db: Database, _ args: JSON, project: String?) throws {
        let id = uuid()
        var payload: JSON = ["id":id,"revision":1,"kind":"note"]
        if let project { payload["project_id"] = project }
        if let task = args["task_id"] { payload["task_id"] = task }
        if let target = args["target"] as? String {
            payload["nested"] = args["nested_key"] as? Bool == true ? [target:true] : ["value":target]
        }
        if let body = args["body"] { payload["body"] = body }
        if let size = args["body_size"] as? Int { payload["body"] = String(repeating:"x",count:size) }
        try db.execute(sql: "INSERT INTO records(id,project_id,type,revision,data) VALUES(?,?,'message',1,?)",
            arguments: [id,project,try jsonString(payload)])
    }

    private func concurrent(project: String, epic: String) throws -> JSON {
        let ready = DispatchSemaphore(value: 0), entered = DispatchSemaphore(value: 0)
        let finished = DispatchSemaphore(value: 0)
        let router = self.router
        let result = ConcurrentResult()
        DispatchQueue.global().async {
            defer { finished.signal() }
            do {
                try router.dbQueue.write { db in
                    try Self.record(db, ["target":epic], project: nil)
                    ready.signal()
                    guard entered.wait(timeout: .now() + 2) == .success else { throw CoreError("FIXTURE_TIMEOUT","delete did not start") }
                    Thread.sleep(forTimeInterval: 0.03)
                }
            } catch { result.set(error) }
        }
        guard ready.wait(timeout: .now() + 2) == .success else { throw CoreError("FIXTURE_TIMEOUT","write did not reach its barrier") }
        entered.signal()
        let outcome: String
        do {
            _ = try call("epic_delete", ["project_id":project,"epic_id":epic,"expected_revision":1])
            outcome = "deleted"
        } catch let error as CoreError { outcome = error.code }
        guard finished.wait(timeout: .now() + 2) == .success else { throw CoreError("FIXTURE_TIMEOUT","write did not finish") }
        if let error = result.get() { throw error }
        let stillExists = try router.dbQueue.read { db in
            try Int.fetchOne(db,sql:"SELECT COUNT(*) FROM records WHERE id=?",arguments:[epic]) == 1
        }
        return ["deletion":outcome,"still_exists":stillExists]
    }
}

private final class ConcurrentResult: @unchecked Sendable {
    private let lock = NSLock()
    private var error: Error?
    func set(_ value: Error) { lock.withLock { error = value } }
    func get() -> Error? { lock.withLock { error } }
}
