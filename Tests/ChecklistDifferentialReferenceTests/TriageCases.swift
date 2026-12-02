import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class TriageCases: XCTestCase {
    func test3B() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3B_RUN"] else {
            throw XCTSkip("Run through the package 3B differential gate")
        }
        let run = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let names = try XCTUnwrap(JSONSerialization.jsonObject(
            with: Data(contentsOf: run.appendingPathComponent("scenarios.json"))) as? JSON)
        let selected = ProcessInfo.processInfo.environment["CHECKLIST_3B_CASE"]
        var results: JSON = [:]
        for name in names.keys.sorted() where selected == nil || selected == name {
            let root = run.appendingPathComponent(name, isDirectory: true)
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
            let fixture = try TriageReference(root: root)
            defer { try? fixture.router.closeStore() }
            let observed: JSON
            switch name {
            case "membership": observed = try fixture.membership()
            case "orchestration": observed = try fixture.orchestration()
            case "transition": observed = try fixture.transition()
            default: throw CoreError("INVALID_FIXTURE", name)
            }
            XCTAssertEqual(try jsonString(observed), try jsonString(try XCTUnwrap(names[name])), name)
            results[name] = observed
        }
        XCTAssertFalse(results.isEmpty)
        let data = try JSONSerialization.data(withJSONObject: results, options: [.sortedKeys])
        try data.write(to: run.appendingPathComponent("observed.json"), options: .withoutOverwriting)
    }
}

private final class TriageReference {
    let router: CommandRouter
    let owner = Caller(role: "owner", installation: "fixture-owner", projectIDs: [])
    let workspace: String
    let project: String

    init(root: URL) throws {
        router = try CommandRouter(root: root)
        workspace = root.path
        let result = try router.handle(method: "project_create", params: [
            "name": "Triage fixture", "key_prefix": "TF", "root_path": root.path, "command_id": uuid()
        ], caller: owner)
        project = try XCTUnwrap((result["data"] as? JSON)?["id"] as? String)
    }

    func command(_ method: String, _ arguments: JSON, _ caller: Caller? = nil) throws -> JSON {
        var input = arguments
        input["project_id"] = project
        if !CommandRouter.readMethods.contains(method) { input["command_id"] = uuid() }
        let wire = try router.handle(method: method, params: input, caller: caller ?? owner)
        if let error = wire["error"] as? JSON {
            throw CoreError(error["code"] as? String ?? "UNKNOWN", error["message"] as? String ?? "",
                            details: error["details"] as? JSON ?? [:])
        }
        return try XCTUnwrap(wire["data"] as? JSON)
    }

    func failure(_ body: () throws -> JSON) throws -> CoreError {
        do { _ = try body() } catch let error as CoreError { return error }
        XCTFail("Expected a refusal")
        return CoreError("UNEXPECTED_SUCCESS", "")
    }

    private func agent(_ name: String) throws -> Caller {
        let session = uuid(), domain = "fixture-\(name)"
        _ = try command("session_register", [
            "session_id": session, "installation": domain, "provider": "codex",
            "role": "worker", "workspace": workspace, "execution_domain": domain
        ])
        return Caller(role: "worker", installation: domain, projectIDs: [project],
                      sessionID: session, workspace: workspace, executionDomain: domain)
    }

    private func id(_ record: JSON) -> String { record["id"] as! String }

    private func list(_ group: JSON) throws -> JSON {
        let data = try command("triage_list", ["triage_id": id(group)])
        return try XCTUnwrap((data["groups"] as? [JSON])?.first)
    }

    private func ticket(_ task: JSON) throws -> JSON {
        try router.dbQueue.read { try router.record($0, id(task), type: "task") }
    }

    private func exit(_ group: JSON, _ index: Int) throws -> String {
        let records = try XCTUnwrap(group["membership_history"] as? [JSON])
        return try XCTUnwrap((records[index]["exit"] as? JSON)?["reason"] as? String)
    }

    private func memberIDs(_ group: JSON) -> [String] { group["task_ids"] as? [String] ?? [] }

    private func returnTriage(_ group: JSON) -> String? {
        (group["members"] as? [JSON])?.first?["return_triage_id"] as? String
    }

    private func epic(_ name: String) throws -> JSON { try command("epic_create", ["name": name]) }

    private func task(_ name: String, _ epic: JSON) throws -> JSON {
        try command("task_create", ["title": name, "brief": "Synthetic", "epic_id": id(epic)])
    }

    private func plan(_ name: String) throws -> JSON {
        try command("triage_create", ["name": name, "purpose": "Fixture", "phase": "review"])
    }

    private func change(_ group: JSON, _ task: JSON, _ action: String, _ caller: Caller? = nil) throws -> JSON {
        let current = try list(group)
        return try command("group_membership", [
            "group_id": id(group), "task_id": id(task), "expected_revision": current["revision"]!, "action": action
        ], caller)
    }

    private func start(_ caller: Caller, _ name: String) throws -> JSON {
        try command("triage_orchestrate", ["action": "start", "name": name], caller)
    }

    private func orchestration(_ group: JSON, _ action: String, _ caller: Caller? = nil) throws -> JSON {
        try command("triage_orchestrate", [
            "triage_id": id(group), "expected_revision": group["revision"]!,
            "action": action, "reason": "Fixture coordination"
        ], caller)
    }

    private func work(_ task: JSON, _ event: TriageMembershipEvent, _ caller: Caller? = nil, _ category: String? = nil) throws {
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) {
                var stored = try router.record(db, id(task), type: "task")
                if let category {
                    stored["status_id"] = try router.status(db, project, category)["id"]
                    stored = router.revised(stored)
                    try router.save(db, stored, type: "task")
                }
                try router.applyTriageMembership(db, task: stored, caller: caller ?? owner, event: event)
                return .commit
            }
        }
    }

    func membership() throws -> JSON {
        let e = try epic("Stable Epic"), other = try epic("Other Epic")
        let x = try task("Implementation", e), y = try task("Unattached control", other)
        let plan = try plan("Plan")
        let a = try agent("implementation"), b = try agent("review"), helper = try agent("helper")
        let i = try start(a, "Implement"), r = try start(b, "Review")
        _ = try change(plan, x, "add")
        try work(x, .claim(review: false), helper)
        let empty = try list(plan)
        _ = try change(i, x, "add", a)
        let foreign = try failure { try change(i, y, "add", helper) }
        try work(x, .claim(review: false), helper, "active")
        let kept = try memberIDs(list(i)) == [id(x)]
        try work(x, .submission, helper, "review")
        let recorded = try returnTriage(list(i)) == id(i)
        try work(x, .claim(review: true), b)
        let moved = try memberIDs(list(i)).isEmpty && memberIDs(list(r)) == [id(x)]
        let carried = try returnTriage(list(r)) == id(i)
        try work(x, .verdictReturn, b, "queued")
        let returned = try memberIDs(list(i)) == [id(x)] && memberIDs(list(r)).isEmpty
        try work(x, .status, nil, "done")
        let done = try list(i)
        _ = try change(i, y, "add", a)
        let removed = try change(i, y, "remove")
        let open = try router.dbQueue.read { db in
            try [x, y].reduce(0) { try $0 + router.currentTriages(db, project: project, taskID: id($1)).count }
        }
        return try [
            "plan_claim_exit": exit(empty, 0), "empty_plan_archived": empty["archived"]!, "foreign_add": foreign.code,
            "helper_retained": kept, "return_recorded": recorded, "review_moved": moved, "review_carried": carried,
            "returned": returned, "done_exit": exit(done, 1), "done_members": done["member_count"]!,
            "removed_exit": exit(removed, 2), "open_intervals": open,
            "stable_epics": ticket(x)["epic_id"] as? String == id(e) && ticket(y)["epic_id"] as? String == id(other)
        ]
    }

    func orchestration() throws -> JSON {
        let a = try agent("original"), b = try agent("successor")
        let initial = try start(a, "Owned")
        let duplicate = try failure { try start(a, "Duplicate") }
        let e = try epic("Stable Epic"), x = try task("Member", e)
        let group = try change(initial, x, "add", a)
        let session = try XCTUnwrap(a.sessionID), domain = try XCTUnwrap(a.executionDomain)
        let generation = try router.dbQueue.read { db in
            try router.sessionGeneration(router.record(db, session, type: "session"))
        }
        _ = try router.reconcileVerifiedNativeClosure(VerifiedNativeClosure(
            projectID: project, sessionID: session, installation: a.installation, executionDomain: domain,
            provider: "codex", authorizationGeneration: generation, processState: "gone", registryState: "absent",
            registryDigest: nil), caller: Caller(role: "owner", installation: "native-lifecycle", projectIDs: []))
        let next = domain + "-resumed"
        _ = try router.resumeVerifiedNativeSession(NativeSessionResumption(
            projectID: project, sessionID: session, provider: "codex",
            oldInstallation: a.installation, oldExecutionDomain: domain, newInstallation: next,
            newExecutionDomain: next), caller: Caller(role: "owner", installation: "native-thread-bootstrap", projectIDs: []))
        let resumed = Caller(role: "worker", installation: next, projectIDs: [project], sessionID: session,
                             workspace: workspace, executionDomain: next)
        let after = try list(group)
        let rejectedCheckpoint = try failure { try orchestration(after, "checkpoint", resumed) }
        let rebound = try orchestration(after, "resume", resumed)
        let duplicateRebind = try failure { try start(resumed, "Duplicate again") }
        let taken = try orchestration(rebound, "takeover", b)
        let former = try failure { try orchestration(taken, "checkpoint", resumed) }
        let current = try orchestration(taken, "checkpoint", b)
        let finished = try orchestration(current, "finish", b)
        let empty = try start(b, "Empty")
        let archived = try orchestration(empty, "finish")
        return try [
            "duplicate": duplicate.code, "duplicate_after_rebind": duplicateRebind.code,
            "fenced_before_resume": after["orchestration_connection"] as? String == "recovery_required",
            "checkpoint_before_resume": rejectedCheckpoint.code,
            "verified_rebind": (rebound["orchestrator"] as? JSON)?["session_id"] as? String == session
                && rebound["orchestration_connection"] as? String == "current"
                && (rebound["orchestration"] as? JSON)?["resumed_from_orchestration_id"] as? String
                    == (after["orchestration"] as? JSON)?["id"] as? String
                && (rebound["orchestration"] as? JSON)?["id"] as? String != (after["orchestration"] as? JSON)?["id"] as? String,
            "takeover": (taken["orchestrator"] as? JSON)?["session_id"] as? String == b.sessionID
                && (taken["orchestration"] as? JSON)?["takeover_from_orchestration_id"] as? String
                    == (rebound["orchestration"] as? JSON)?["id"] as? String,
            "former_checkpoint": former.code, "finish_plan": finished["plan"]!,
            "finish_archived": finished["archived"]!, "finish_members": finished["member_count"]!,
            "empty_finish_archived": archived["archived"]!, "stable_epic": ticket(x)["epic_id"] as? String == id(e)
        ]
    }

    private func transitionInput(_ group: JSON, _ tasks: [JSON], _ action: String) -> JSON {
        [
            "triage_id": id(group), "expected_revision": group["revision"]!, "action": action,
            "expected_member_revisions": Dictionary(uniqueKeysWithValues: tasks.map { (id($0), $0["revision"]!) })
        ]
    }

    private func block(_ task: JSON, _ active: Bool) throws {
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) {
                var stored = try router.record(db, id(task), type: "task")
                stored["active_verification_request_id"] = active ? "fixture" : nil
                try router.save(db, stored, type: "task")
                return .commit
            }
        }
    }

    func transition() throws -> JSON {
        let a = try agent("transition")
        let plan = try plan("Atomic"), destination = try self.plan("Destination")
        let e = try epic("Stable Epic"), x = try task("First", e), y = try task("Second", e)
        _ = try change(plan, x, "add")
        let group = try change(plan, y, "add")
        try block(y, true)
        let blocked = try failure { try command("triage_transition", transitionInput(group, [x,y], "defer"), a) }
        let hint = try XCTUnwrap((blocked.details["blockers"] as? [JSON])?.first)
        let noPartial = try number(ticket(x), "revision") == number(x, "revision")
            && number(list(group), "revision") == number(group, "revision")
        try block(y, false)
        let ok = try command("triage_transition", transitionInput(group, [x,y], "defer"), a)
        let transitioned = try XCTUnwrap(ok["triage"] as? JSON)
        let currentX = try ticket(x), currentY = try ticket(y)
        let same = try command("triage_transition", transitionInput(transitioned, [currentX,currentY], "defer"), a)
        let sameGroup = try XCTUnwrap(same["triage"] as? JSON)
        let sameKept = try number(sameGroup, "revision") == number(transitioned, "revision")
            && number(ticket(x), "revision") == number(currentX, "revision")
        let subset = try failure {
            try command("triage_transition", transitionInput(transitioned, [currentX], "block"), a)
        }
        let noDirection = try failure {
            try command("triage_transition", transitionInput(transitioned, [currentX,currentY], "complete"), a)
        }
        // SQLite serializes these writers. Issue the same stale intent after the
        // eligible caller's move, the winning order forced by the PostgreSQL barrier.
        let stale = transitionInput(transitioned, [currentX,currentY], "cancel")
        _ = try change(destination, x, "add", a)
        let raced = try failure { try command("triage_transition", stale, a) }
        let after = try list(transitioned)
        let raceKept = try memberIDs(after) == [id(y)] && memberIDs(list(destination)) == [id(x)]
            && number(ticket(x), "revision") == number(currentX, "revision")
            && number(ticket(y), "revision") == number(currentY, "revision")
        let canceled = try command("triage_transition", transitionInput(after, [currentY], "cancel"), a)
        let canceledGroup = try XCTUnwrap(canceled["triage"] as? JSON)
        return try [
            "blocked": blocked.code, "blocker": XCTUnwrap(hint["code"]), "no_partial": noPartial,
            "transition_status": XCTUnwrap(transitioned["status_category"]), "transition_count": XCTUnwrap(transitioned["member_count"]),
            "changed": XCTUnwrap(ok["changed_task_ids"] as? [String]).count,
            "same_status_no_op": XCTUnwrap(same["no_op"]), "same_status_unchanged": sameKept,
            "subset_revision": subset.code,
            "no_direction_cursor": noDirection.code, "raced": raced.code, "no_partial_race": raceKept,
            "cancel_exit": exit(canceledGroup, 1), "cancel_archived": XCTUnwrap(canceledGroup["archived"]),
            "stable_epics": ticket(x)["epic_id"] as? String == id(e) && ticket(y)["epic_id"] as? String == id(e)
        ]
    }

    private func number(_ record: JSON, _ field: String) -> Int { record[field] as! Int }
}
