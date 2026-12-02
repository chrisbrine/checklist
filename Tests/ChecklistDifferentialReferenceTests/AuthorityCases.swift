import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class AuthorityCases: XCTestCase {
    func test3C() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3C_RUN"] else {
            throw XCTSkip("Run through the package 3C differential gate")
        }
        let run = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let expected = try XCTUnwrap(JSONSerialization.jsonObject(
            with: Data(contentsOf: run.appendingPathComponent("scenarios.json"))) as? JSON)
        let selected = ProcessInfo.processInfo.environment["CHECKLIST_3C_CASE"]
        var results: JSON = [:]
        for name in expected.keys.sorted() where selected == nil || name == selected {
            let root = run.appendingPathComponent(name, isDirectory: true)
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
            let fixture = try AuthorityReference(root)
            defer { try? fixture.router.closeStore() }
            let actual = try fixture.observe(name)
            XCTAssertEqual(try jsonString(actual), try jsonString(try XCTUnwrap(expected[name])), name)
            results[name] = actual
        }
        XCTAssertFalse(results.isEmpty)
        try JSONSerialization.data(withJSONObject: results, options: [.sortedKeys])
            .write(to: run.appendingPathComponent("observed.json"), options: .withoutOverwriting)
    }
}

private final class AuthorityReference: @unchecked Sendable {
    let router: CommandRouter
    let workspace: URL
    let owner = Caller(role: "owner", installation: "fixture-owner", projectIDs: [])
    let project: String
    let epic: String

    init(_ root: URL) throws {
        workspace = root.appendingPathComponent("workspace", isDirectory: true)
        try FileManager.default.createDirectory(at: workspace, withIntermediateDirectories: false)
        let store = root.appendingPathComponent("store", isDirectory: true)
        try FileManager.default.createDirectory(at: store, withIntermediateDirectories: false)
        router = try CommandRouter(root: store)
        let p = try router.handle(method: "project_create", params: [
            "name": "Authority fixture", "key_prefix": "AF", "root_path": workspace.path, "command_id": uuid()
        ], caller: owner)
        project = try XCTUnwrap((p["data"] as? JSON)?["id"] as? String)
        let e = try router.handle(method: "epic_create", params: [
            "project_id": project, "name": "Authority cases", "command_id": uuid()
        ], caller: owner)
        epic = try XCTUnwrap((e["data"] as? JSON)?["id"] as? String)
    }

    func command(_ method: String, _ arguments: JSON, _ caller: Caller? = nil, project other: String? = nil) throws -> JSON {
        var input = arguments
        input["project_id"] = other ?? project
        if !CommandRouter.readMethods.contains(method) { input["command_id"] = uuid() }
        let wire = try router.handle(method: method, params: input, caller: caller ?? owner)
        if let error = wire["error"] as? JSON {
            throw CoreError(error["code"] as? String ?? "UNKNOWN", error["message"] as? String ?? "")
        }
        return try XCTUnwrap(wire["data"] as? JSON)
    }

    func failure(_ body: () throws -> JSON) throws -> String {
        do { _ = try body() }
        catch let error as CoreError { return error.code }
        XCTFail("Expected refusal")
        return "UNEXPECTED_SUCCESS"
    }

    func agent(_ name: String, project other: String? = nil, root: URL? = nil) throws -> Caller {
        let session = uuid(), domain = "codex:fixture-\(name)", path = (root ?? workspace).path
        _ = try command("session_register", [
            "session_id": session, "installation": "fixture-\(name)", "provider": "codex",
            "role": "worker", "workspace": path, "execution_domain": domain
        ], project: other)
        return Caller(role: "worker", installation: "fixture-\(name)", projectIDs: [other ?? project],
                      sessionID: session, workspace: path, executionDomain: domain)
    }

    func ready(_ name: String, assigned: Any? = nil, project other: String? = nil, epic target: String? = nil,
               kind: String = "work") throws -> JSON {
        let ticket = try command("task_create", ["title": name, "brief": "Synthetic requirement",
                                                "epic_id": target ?? epic, "kind": kind], project: other)
        var patch: JSON = ["readiness": "ready"]
        if let assigned { patch["planned_assignee"] = assigned; patch["assignment_reason"] = "Synthetic preference" }
        return try command("task_edit", ["task_id": id(ticket), "expected_revision": ticket["revision"]!, "patch": patch],
                           project: other)
    }

    func id(_ value: JSON) -> String { value["id"] as! String }

    func record(_ type: String, _ id: String) throws -> JSON {
        try router.dbQueue.read { try router.record($0, id, type: type) }
    }

    func status(_ task: JSON) throws -> String {
        let result = try command("task_get", ["task_id": id(task)])
        return try XCTUnwrap(result["status_category"] as? String)
    }

    func auth(_ claim: JSON, adding: JSON = [:]) -> JSON {
        ["attempt_id": id(claim), "claim_token": claim["claim_token"]!].merging(adding) { _, new in new }
    }

    func files(_ path: String) -> [JSON] { [["path": path, "access": "write"]] }

    func lanes(_ units: Int) -> [JSON] { [["lane_id": "worker", "units": units]] }

    func setWorkerLaneCapacity(_ units: Int) throws {
        let current = try record("project", project)
        _ = try command("policy_apply", ["expected_revision": current["revision"]!,
            "policy": ["lane_capacities": ["worker": units]]])
    }

    func claim(_ task: JSON, _ worker: Caller, _ path: String? = nil, units: Int? = nil,
               project other: String? = nil) throws -> JSON {
        var input: JSON = ["task_id": id(task), "expected_revision": task["revision"]!]
        if let path { input["file_scopes"] = files(path) }
        if let units { input["lane_scopes"] = lanes(units) }
        return try command("work_claim", input, worker, project: other)
    }

    func observe(_ name: String) throws -> JSON {
        switch name {
        case "claim": return try claimCase()
        case "reservation": return try reservation()
        case "children": return try children()
        case "transfer": return try transfer()
        case "recovery": return try recovery()
        case "closure": return try closure()
        case "review": return try review()
        default: throw CoreError("INVALID_FIXTURE", name)
        }
    }

    private func claimCase() throws -> JSON {
        let a = try agent("race-a"), b = try agent("race-b")
        let task = try ready("Race")
        let ticket = id(task)
        let revision = try XCTUnwrap(task["revision"] as? Int)
        let results = LockedResults()
        DispatchQueue.concurrentPerform(iterations: 2) { index in
            do {
                _ = try self.command("work_claim", ["task_id": ticket, "expected_revision": revision], index == 0 ? a : b)
                results.append("success")
            } catch let error as CoreError { results.append(error.code) }
            catch { results.append("unexpected") }
        }
        XCTAssertEqual(results.values.filter { $0 == "success" }.count, 1)
        XCTAssertTrue(results.values.contains("REVISION_CONFLICT") || results.values.contains("CLAIM_CONFLICT"))
        let assigned = try ready("Owner", assigned: "human")
        let preference = try ready("Preference", assigned: ["kind": "agent", "session_id": b.sessionID!, "provider": "codex"])
        _ = try claim(preference, a)
        return try ["one_winner": true, "status": status(task),
                    "owner": failure { try claim(assigned, a) }, "planned_preference": status(preference)]
    }

    private func reservation() throws -> JSON {
        let a = try agent("scope-a"), b = try agent("scope-b")
        let src = workspace.appendingPathComponent("src", isDirectory: true)
        try FileManager.default.createDirectory(at: src, withIntermediateDirectories: false)
        try FileManager.default.createSymbolicLink(atPath: workspace.appendingPathComponent("alias").path, withDestinationPath: "src")
        _ = try claim(ready("Writer"), a, "src")
        let exact = try ready("Alias"), ancestor = try ready("Ancestor"), child = try ready("Descendant")
        let distinct = workspace.deletingLastPathComponent().appendingPathComponent("workspace-other")
        try FileManager.default.createDirectory(at: distinct, withIntermediateDirectories: false)
        let otherWire = try router.handle(method: "project_create", params: [
            "name": "Overlapping project", "key_prefix": "AG", "root_path": distinct.path, "command_id": uuid()
        ], caller: owner)
        let other = id(try XCTUnwrap(otherWire["data"] as? JSON))
        // Swift project enrollment refuses overlapping roots. Model an imported
        // binding to exercise the global conflict check independently of enrollment.
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) {
                var bound = try router.record(db, other, type: "project")
                bound["root_path"] = src.resolvingSymlinksInPath().path
                try router.save(db, router.revised(bound), type: "project")
                return .commit
            }
        }
        let e = try command("epic_create", ["name": "Other fixture"], project: other)
        let foreign = try ready("Foreign", project: other, epic: id(e))
        let c = try agent("foreign", project: other, root: src)
        let lookalike = try claim(ready("Lookalike"), b, "src-other")
        let long = String(repeating: "nested/", count: 83) + "leaf"
        let longClaim = try claim(ready("Long"), b, long)
        let longPath = (longClaim["file_scopes"] as? [JSON])?.first?["path"] as? String
        return try ["exact_alias": failure { try claim(exact, b, "alias") },
                    "ancestor": failure { try claim(ancestor, b, workspace.path) },
                    "descendant": failure { try claim(child, b, "alias/descendant") },
                    "cross_project": failure { try claim(foreign, c, "foreign", project: other) },
                    "component_boundary": lookalike["state"] as? String == "active",
                    "long_path": longPath?.hasSuffix(long) == true && (longPath?.utf8.count ?? 0) > 512]
    }

    private func children() throws -> JSON {
        let a = try agent("parent"), b = try agent("child"), c = try agent("sibling")
        let recipient = try agent("handoff")
        try setWorkerLaneCapacity(3)
        let task = try ready("Parent")
        let root = try claim(task, a, "tree", units: 3)
        func offer(_ target: Caller, path: String, units: Int) throws -> JSON {
            try command("work_delegate", auth(root, adding: [
                "child_session_id": target.sessionID!, "file_scopes": files(path), "lane_scopes": lanes(units)
            ]), a)
        }
        let offered = try offer(b, path: "tree/a", units: 2)
        let child = try command("work_child_accept", ["delegation_id": id(offered)], b)
        let overlap = try offer(c, path: "tree/a/deep", units: 1)
        let full = try offer(c, path: "tree/b", units: 2)
        let release = try failure { try command("work_release", auth(root, adding: ["reason": "Still writing"]), a) }
        let overlapCode = try failure { try command("work_child_accept", ["delegation_id": id(overlap)], c) }
        let fullCode = try failure { try command("work_child_accept", ["delegation_id": id(full)], c) }
        let sibling = try command("work_delegate", auth(root, adding: [
            "child_session_id": c.sessionID!, "lane_scopes": lanes(1)
        ]), a)
        _ = try command("work_child_accept", ["delegation_id": id(sibling)], c)
        let handoff = try command("work_handoff_offer", auth(child, adding: [
            "target_session_id": recipient.sessionID!, "summary": "Continue the delegated work"
        ]), b)
        let replacement = try command("work_handoff_accept", ["offer_id": id(handoff)], recipient)
        let end = try command("work_release", auth(replacement, adding: ["reason": "Released child"]), recipient)
        return try ["same_parent": child["parent_attempt_id"] as? String == id(root),
                    "parent_kept": record("task", id(task))["active_attempt_id"] as? String == id(root),
                    "overlap": overlapCode, "sibling_full": fullCode,
                    "parent_release": release, "child_release": end["state"]!,
                    "handoff_source": record("attempt", id(child))["state"]!,
                    "handoff_units": XCTUnwrap((replacement["lane_scopes"] as? [JSON])?.first?["units"]),
                    "handoff_parent_kept": replacement["parent_attempt_id"] as? String == id(root)
                        && record("task", id(task))["active_attempt_id"] as? String == id(root)]
    }

    private func transfer() throws -> JSON {
        let a = try agent("holder"), b = try agent("takeover"), c = try agent("handoff")
        try setWorkerLaneCapacity(3)
        let task = try ready("Transfer")
        let first = try claim(task, a, "transfer", units: 3)
        let t = try record("task", id(task))
        let second = try command("work_takeover", [
            "task_id": id(task), "expected_revision": t["revision"]!, "reason": "Earlier holder unavailable"
        ], b)
        let late = try failure {
            try command("work_checkpoint", auth(first, adding: ["progress": "Late"]), a)
        }
        let notices = try XCTUnwrap(second["takeover_notices"] as? [JSON])
        let deliveries = notices.flatMap { $0["deliveries"] as? [JSON] ?? [] }
        let notice = deliveries.contains { $0["recipient_session_id"] as? String == a.sessionID && $0["state"] as? String == "queued" }
        let offer = try command("work_handoff_offer", auth(second, adding: [
            "target_session_id": c.sessionID!, "summary": "Ready to continue"
        ]), b)
        let retained = try record("attempt", id(second))["state"] as? String == "active"
        let accept = ["offer_id": id(offer)]
        try setWorkerLaneCapacity(2)
        let refusal = try failure { try command("work_handoff_accept", accept, c) }
        let checkpoint = try command("work_checkpoint", auth(second, adding: [
            "progress": "Still holding the lane after refusal"
        ]), b)
        try setWorkerLaneCapacity(3)
        let third = try command("work_handoff_accept", accept, c)
        return try ["new_holder": second["session_id"] as? String == b.sessionID, "old_token": late,
                    "holder_notice": notice, "offer_retains": retained, "handoff_target": third["session_id"] as? String == c.sessionID,
                    "handoff_source": record("attempt", id(second))["state"]!, "handoff_refusal": refusal,
                    "retained_units": XCTUnwrap((checkpoint["lane_scopes"] as? [JSON])?.first?["units"]),
                    "handoff_units": XCTUnwrap((third["lane_scopes"] as? [JSON])?.first?["units"]),
                    "handoff_holder_kept": record("task", id(task))["active_attempt_id"] as? String == id(third)]
    }

    private func recovery() throws -> JSON {
        let a = try agent("recovery"), task = try ready("Recovery")
        let first = try claim(task, a)
        let sessionID = try XCTUnwrap(a.sessionID)
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) {
                var session = try router.record(db, sessionID, type: "session")
                session["authorization_generation"] = uuid()
                try router.save(db, router.revised(session), type: "session")
                return .commit
            }
        }
        let stale = try failure { try command("work_checkpoint", auth(first, adding: ["progress": "Old token"]), a) }
        let t = try record("task", id(task))
        var recovery: JSON = ["task_id": id(task), "attempt_id": id(first), "expected_revision": t["revision"]!,
                              "action": "confirm_stopped_revoke", "reason": "Verified stop"]
        let noStop = try failure { try command("work_recover", recovery) }
        recovery["observation_refs"] = ["verified process stop"]
        recovery["file_state_refs"] = ["inspected"]
        _ = try command("work_recover", recovery)
        recovery["expected_revision"] = try record("task", id(task))["revision"]!
        return try ["stale_generation": stale, "no_stop": noStop, "status": status(task),
                    "ended": failure { try command("work_recover", recovery) }]
    }

    private func review() throws -> JSON {
        let a = try agent("implementer"), b = try agent("reviewer")
        let parent = try ready("Prerequisite"), dependent = try ready("Dependent")
        func link(_ required: Bool) throws -> JSON {
            let current = try record("task", id(dependent))
            return try command("task_link", ["task_id": id(dependent), "expected_revision": current["revision"]!,
                "target_task_id": id(parent), "relation": "depends_on", "required": required])
        }
        let edge = try XCTUnwrap(link(true)["relation"] as? JSON)
        let blocked = try failure { try claim(record("task", id(dependent)), a) }
        let before = try record("task", id(dependent))
        _ = try command("task_link", ["task_id": id(dependent), "expected_revision": before["revision"]!,
                                            "relation_id": id(edge), "action": "remove"])
        _ = try link(false)
        _ = try claim(record("task", id(dependent)), a)
        let ordered = try status(dependent)
        func submitted(_ title: String) throws -> (ticket: JSON, result: JSON) {
            let task = try ready(title, kind: "question")
            let attempt = try claim(task, a)
            let reply = try command("work_submit", auth(attempt, adding: [
                "acceptance_revision": 1,
                "evidence_manifest": ["kind": "decision", "decision": ["text": "A synthetic exact decision."]]
            ]), a)
            return (try record("task", id(task)), reply)
        }
        let target = try submitted("Target"), alternate = try submitted("Another ticket")
        func reviewInput(_ result: JSON) throws -> JSON {
            let requests = try XCTUnwrap(result["review_request_ids"] as? [String])
            return ["task_id": id(target.ticket), "expected_revision": target.ticket["revision"]!,
                    "phase": "review", "gate": "review", "review_request_id": try XCTUnwrap(requests.first),
                    "target_manifest_id": result["manifest_id"]!]
        }
        let wrong = try failure { try command("work_claim", reviewInput(alternate.result), b) }
        let contributor = try failure { try command("work_claim", reviewInput(target.result), a) }
        _ = try command("work_claim", reviewInput(target.result), b)
        return try ["required": blocked, "ordering_only": ordered, "wrong_target": wrong,
                    "contributor": contributor, "review": status(target.ticket)]
    }

    private func closure() throws -> JSON {
        let a = try agent("closed"), b = try agent("pickup"), task = try ready("Closure")
        let first = try claim(task, a, "closure")
        let session = try record("session", a.sessionID!)
        let lifecycle = Caller(role: "owner", installation: "native-lifecycle", projectIDs: [])
        func proof(_ registry: String) -> VerifiedNativeClosure {
            VerifiedNativeClosure(projectID: project, sessionID: a.sessionID!, installation: a.installation,
                executionDomain: a.executionDomain!, provider: "codex", authorizationGeneration: router.sessionGeneration(session),
                processState: "gone", registryState: registry, registryDigest: nil)
        }
        let unproven = try failure { try router.reconcileVerifiedNativeClosure(proof("unknown"), caller: lifecycle) }
        let closed = try router.reconcileVerifiedNativeClosure(proof("absent"), caller: lifecycle)
        let queued = try status(task) == "queued"
        let updated = try record("task", id(task))
        _ = try claim(updated, b, "closure")
        return try ["unproven": unproven, "ended": closed["state"] as? String == "ended",
                    "released": closed["released_attempt_ids"] as? [String] == [id(first)], "queued": queued,
                    "pickup": status(task)]
    }
}

private final class LockedResults: @unchecked Sendable {
    private let lock = NSLock()
    private var stored: [String] = []
    var values: [String] { lock.withLock { stored } }
    func append(_ value: String) { lock.withLock { stored.append(value) } }
}
