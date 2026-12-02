import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class MediaAuthoringCases: XCTestCase {
    func test3Ga() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3GA_RUN"] else {
            throw XCTSkip("Run through the 3Ga differential gate")
        }
        let directory = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let script = try XCTUnwrap(JSONSerialization.jsonObject(
            with: Data(contentsOf: directory.appendingPathComponent("3Ga.json"))
        ) as? JSON)
        XCTAssertEqual(script["version"] as? Int, 1)
        let reference = try MediaAuthoringReference(directory: directory)
        defer { try? reference.router.closeStore() }
        let result = try reference.run(try XCTUnwrap(script["steps"] as? [JSON]))
        try JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])
            .write(to: directory.appendingPathComponent("3Ga-result.json"), options: .withoutOverwriting)
    }
}

private final class MediaAuthoringReference {
    let router: CommandRouter
    let owner: Caller
    private let project: String
    private let foreign: String
    private let worker: Caller
    private let peer: Caller
    private var bindings: JSON = [:]

    init(directory: URL) throws {
        let root = directory.appendingPathComponent("swift", isDirectory: true)
        let workspace = directory.appendingPathComponent("workspace", isDirectory: true)
        let foreignWorkspace = directory.appendingPathComponent("foreign-workspace", isDirectory: true)
        for path in [root, workspace, foreignWorkspace] {
            try FileManager.default.createDirectory(at: path, withIntermediateDirectories: false)
        }
        let router = try CommandRouter(root: root)
        let owner = Caller(role: "owner", installation: "fixture-owner", projectIDs: [])
        self.router = router
        self.owner = owner
        router.configureCommandOperations(on: DispatchQueue(label: "checklist.3ga.operations"))
        func create(_ name: String, at path: URL) throws -> String {
            let result = try router.handle(method: "project_create",
                params: ["command_id": uuid(), "name": name, "root_path": path.path], caller: owner)
            return try XCTUnwrap((result["data"] as? JSON)?["id"] as? String)
        }
        let home = try create("3Ga synthetic", at: workspace)
        project = home
        foreign = try create("3Ga foreign synthetic", at: foreignWorkspace)
        func session(_ label: String) throws -> Caller {
            let id = uuid()
            _ = try router.handle(method: "session_register", params: [
                "command_id":uuid(), "project_id":home, "provider":"codex", "label":label,
                "session_id":id, "workspace":workspace.path
            ], caller: owner)
            return Caller(role: "worker", installation: label, projectIDs: [home], sessionID: id, workspace: workspace.path)
        }
        worker = try session("Fixture worker")
        peer = try session("Fixture peer")
    }

    func run(_ steps: [JSON]) throws -> JSON {
        var output: JSON = [:]
        for step in steps {
            let name = try XCTUnwrap(step["id"] as? String)
            let method = try XCTUnwrap(step["method"] as? String)
            let args = try XCTUnwrap(try expand(step["params"] as Any) as? JSON)
            let role = step["caller"] as? String ?? "owner"
            let result: JSON
            do {
                result = try invoke(method, args: args, role: role, project: step["foreign"] as? Bool == true ? foreign : project)
            } catch let error as CoreError {
                XCTAssertEqual(error.code, step["code"] as? String, "\(name): \(error.message)")
                output[name] = ["code":error.code]
                continue
            }
            XCTAssertNil(step["code"], "\(name) unexpectedly succeeded")
            for (key, path) in step["bind"] as? [String:String] ?? [:] {
                let value = try XCTUnwrap(select(result,path),"\(name) binding \(key)")
                XCTAssertFalse(value is NSNull)
                XCTAssertNil(bindings.updateValue(value,forKey:key))
            }
            for path in step["omit"] as? [String] ?? [] {
                XCTAssertNil(select(result,path),"\(name) exposed \(path)")
            }
            let expected = step["expect"] as? JSON ?? [:]
            for (path, template) in expected {
                let observed = try XCTUnwrap(select(result,path),"\(name) \(path)")
                XCTAssertEqual(try jsonString([observed]),try jsonString([expand(template)]),"\(name) \(path)")
            }
            output[name] = ["check":expected,"omit":step["omit"] ?? NSNull()]
        }
        return output
    }

    private func invoke(_ method: String, args: JSON, role: String, project: String) throws -> JSON {
        if method == "fixture_policy" {
            try router.dbQueue.write { db in
                var record = try router.record(db,project,type:"project")
                var policy = record["policy"] as? JSON ?? [:]
                policy["agent_rule_changes"] = args["mode"]
                record["policy"] = policy
                try router.save(db,record,type:"project")
            }
            return [:]
        }
        if method == "fixture_round_times" {
            try router.dbQueue.write { db in
                for (key, value) in [("first", "2026-02-01T00:00:01Z"), ("second", "2026-02-01T00:00:02Z")] {
                    let id = try XCTUnwrap(args[key] as? String)
                    var round = try router.scoped(db,id,project,type:"media_round")
                    round["created_at"] = value
                    try router.save(db,round,type:"media_round")
                }
            }
            return [:]
        }
        if method == "fixture_record" {
            return try router.dbQueue.read { db in
                try router.scoped(db,XCTUnwrap(args["id"] as? String),project,type:XCTUnwrap(args["family"] as? String))
            }
        }
        let method = method == "fixture_publish_text" ? "media_round_publish" : method
        var args = args
        args["project_id"] = project
        let reads = CommandRouter.mediaOwnerReads.union(CommandRouter.mediaWorkerReads)
        if !reads.contains(method) { args["command_id"] = uuid() }
        if role == "owner" {
            return try router.executeMediaOwnerChannel(method:method,params:args,caller:owner)
        }
        return try router.executeMediaWorkerChannel(method:method,params:args,caller:role == "worker" ? worker : peer)
    }

    private func expand(_ input: Any) throws -> Any {
        if let dictionary = input as? JSON {
            if dictionary.count == 1, let key = dictionary["$ref"] as? String {
                return try XCTUnwrap(bindings[key],"unknown binding \(key)")
            }
            return try dictionary.mapValues(expand)
        }
        if let array = input as? [Any] { return try array.map(expand) }
        return input
    }

    private func select(_ data: Any, _ path: String) -> Any? {
        path.split(separator: ".").reduce(Optional(data)) { value, key in
            if let value = value as? JSON { return value[String(key)] }
            if let value = value as? [Any], let index = Int(key), value.indices.contains(index) { return value[index] }
            return nil
        }
    }
}
