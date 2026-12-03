import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class MediaDecisionCases: XCTestCase {
    func testLinkedResults() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3GC_RUN"] else {
            throw XCTSkip("Run through the 3I Swift reference")
        }
        let root = URL(fileURLWithPath: path, isDirectory: true)
        let fixture = try MediaDecisionReference(directory: root)
        defer { try? fixture.router.closeStore() }
        try JSONSerialization.data(withJSONObject: fixture.linkedResults(), options: [.sortedKeys])
            .write(to: root.appendingPathComponent("3Gc-linked-results.json"), options: .withoutOverwriting)
    }

    func testTerminalWarningRouting() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3GC_RUN"] else {
            throw XCTSkip("Run through the 3I Swift reference")
        }
        let root = URL(fileURLWithPath: path, isDirectory: true)
        var trace: JSON = [:]
        for transition in ["canceled", "superseded", "historical-canceled", "last-done"] {
            let fixture = try MediaDecisionReference(directory: root)
            defer { try? fixture.router.closeStore() }
            trace[transition] = try fixture.terminalWarning(transition)
        }
        try JSONSerialization.data(withJSONObject: trace, options: [.sortedKeys])
            .write(to: root.appendingPathComponent("3Gc-terminal.json"), options: .withoutOverwriting)
    }

    func test3Gc() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3GC_RUN"] else {
            throw XCTSkip("Run through the 3Gc differential reference")
        }
        let directory = URL(fileURLWithPath:path,isDirectory:true)
        let fixture = try MediaDecisionReference(directory:directory)
        defer { try? fixture.router.closeStore() }
        let trace = try fixture.run()
        var expected = try XCTUnwrap(fixture.input["trace"] as? JSON)
        // The legacy writer can migrate undecided Draft context inside publication.
        // The server requires an independent signed reconciliation and refreshed preview.
        expected["unreconciled"] = nil
        XCTAssertEqual(try jsonString(trace),try jsonString(expected))
        let data = try JSONSerialization.data(withJSONObject:trace,options:.sortedKeys)
        try data.write(to:directory.appendingPathComponent("3Gc-swift.json"),options:.withoutOverwriting)
        print("3Gc Swift trace SHA-256 \(ChecklistCore.hash(data))")
    }

    func test3GcBulk() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3GC_RUN"] else {
            throw XCTSkip("Run through the 3Gc differential reference")
        }
        let directory = URL(fileURLWithPath:path,isDirectory:true)
        let fixture = try MediaDecisionReference(directory:directory)
        defer { try? fixture.router.closeStore() }
        let trace = try fixture.runBulk()
        let expected = try XCTUnwrap(JSONSerialization.jsonObject(with:
            Data(contentsOf:directory.appendingPathComponent("bulk.json"))) as? JSON)
        XCTAssertEqual(try jsonString(trace),try jsonString(expected))
        let data = try JSONSerialization.data(withJSONObject:trace,options:.sortedKeys)
        try data.write(to:directory.appendingPathComponent("3Gc-swift-bulk.json"),options:.withoutOverwriting)
        print("3Gc Swift bulk trace SHA-256 \(ChecklistCore.hash(data))")
    }

    func test3GcSuccessor() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3GC_RUN"] else {
            throw XCTSkip("Run through the 3Gc differential reference")
        }
        let directory = URL(fileURLWithPath:path,isDirectory:true)
        let fixture = try MediaDecisionReference(directory:directory)
        defer { try? fixture.router.closeStore() }
        let trace = try fixture.runSuccessor()
        let expected = try XCTUnwrap(JSONSerialization.jsonObject(with:
            Data(contentsOf:directory.appendingPathComponent("successor.json"))) as? JSON)
        XCTAssertEqual(try jsonString(trace),try jsonString(expected))
        let data = try JSONSerialization.data(withJSONObject:trace,options:.sortedKeys)
        try data.write(to:directory.appendingPathComponent("3Gc-swift-successor.json"),options:.withoutOverwriting)
        print("3Gc Swift successor trace SHA-256 \(ChecklistCore.hash(data))")
    }
}

private final class MediaDecisionReference {
    let input: JSON
    let router: CommandRouter
    let owner: Caller
    let worker: Caller
    let project: String
    let workspace: URL

    init(directory: URL) throws {
        input = try XCTUnwrap(JSONSerialization.jsonObject(with:Data(contentsOf:directory.appendingPathComponent("scenarios.json"))) as? JSON)
        let root = directory.appendingPathComponent("store-" + uuid(),isDirectory:true)
        workspace = directory.appendingPathComponent("workspace-" + uuid(),isDirectory:true)
        try FileManager.default.createDirectory(at:root,withIntermediateDirectories:false)
        try FileManager.default.createDirectory(at:workspace,withIntermediateDirectories:false)
        router = try CommandRouter(root:root)
        owner = Caller(role:"owner",installation:"fixture-3gc-owner",projectIDs:[])
        let created = try router.handle(method:"project_create",params:["command_id":uuid(),"name":"Media decisions",
            "root_path":workspace.path],caller:owner)
        project = try XCTUnwrap((created["data"] as? JSON)?["id"] as? String)
        let session = uuid()
        _ = try router.handle(method:"session_register",params:["command_id":uuid(),"project_id":project,
            "provider":"codex","label":"3Gc synthetic worker","session_id":session,"workspace":workspace.path],caller:owner)
        worker = Caller(role:"worker",installation:"fixture-3gc-worker",projectIDs:[project],
            sessionID:session,workspace:workspace.path)
        try router.dbQueue.write {db in
            var row = try router.record(db,project,type:"project")
            var policy = row["policy"] as? JSON ?? [:]
            policy["agent_rule_changes"] = "owner_only"
            row["policy"] = policy
            try router.save(db,row,type:"project")
        }
    }

    func run() throws -> JSON {
        var trace: JSON = [:]
        let type = try makeType(slot:"text",layout:"text_compare",reviewInDraft:true)
        let round = try media("media_round_create",["type_id":type["id"]!,"title":"Exact owner review"])
        let takes = try XCTUnwrap(input["text"] as? [String]).map {["slots":[["slot_id":"text","text":$0]]]}
        let item = try media("media_item_create",["round_id":round["id"]!,"title":"Take options","candidates":takes])
        let initial = try publication(round)
        _ = try media("media_context_approve",["kind":"direction","body":input["instruction"]!,
            "round_id":round["id"]!,"item_ids":[item["id"]!]])
        let refreshed = try publication(round)
        XCTAssertNotEqual(try first(initial["items"])["review_basis_signature"] as? String,
            try first(refreshed["items"])["review_basis_signature"] as? String)
        var stale = initial
        stale["expected_revision"] = refreshed["expected_revision"]
        trace["stale_publication"] = try refused {try media("media_round_publish",stale)}
        var oldBasis = refreshed
        var itemWithOldBasis = try first(refreshed["items"])
        itemWithOldBasis["review_basis_signature"] = try first(initial["items"])["review_basis_signature"]
        oldBasis["items"] = [itemWithOldBasis]
        XCTAssertEqual(try refused {try media("media_round_publish",oldBasis)},"MEDIA_BASIS_CHANGED")
        XCTAssertEqual(try media("media_round_header",["round_id":round["id"]!])["state"] as? String,"draft")
        var workerPublish = refreshed
        workerPublish["observed_context_token"] = try media("media_round_get",["round_id":round["id"]!],worker:true)["observed_context_token"]
        trace["worker_publish"] = try refused {try media("media_round_publish",workerPublish,worker:true)}
        let publicationID = uuid()
        // Lose the first reply and recover through the original command.
        _ = try media("media_round_publish",refreshed,command:publicationID)
        let published = try media("media_round_publish",refreshed,command:publicationID)
        let roundID = try XCTUnwrap(round["id"] as? String)
        let manifests = try router.dbQueue.read {db in
            try router.records(db,type:"media_round_manifest",project:project).filter {
                $0["round_id"] as? String == roundID
            }
        }
        XCTAssertEqual(manifests.count,1)
        XCTAssertEqual(manifests.first?["id"] as? String,published["manifest_id"] as? String)
        let itemID = try XCTUnwrap(item["id"] as? String)
        let exact = try publishedItem(itemID,round:round)
        let target = try XCTUnwrap(exact["target"] as? JSON)
        let selection = try first(refreshed["items"])
        XCTAssertEqual(target["published_from_target_id"] as? String,selection["target_id"] as? String)
        XCTAssertEqual(target["review_basis_signature"] as? String,selection["review_basis_signature"] as? String)
        let ids = try XCTUnwrap(target["candidate_ids"] as? [String])
        XCTAssertEqual(ids.count,2)
        var decision = try observed(round)
        decision["disposition"] = "accepted"
        decision["items"] = [["item_id":itemID,"expected_revision":exact["revision"]!,
            "target_id":target["id"]!,"review_basis_signature":target["review_basis_signature"]!,"winner_id":ids[1]]]
        var invalid = decision
        var entry = try first(decision["items"])
        entry["target_id"] = selection["target_id"]
        invalid["items"] = [entry]
        trace["changed_target"] = try refused {try media("media_decide",invalid)}
        trace["worker_decision"] = try refused {try media("media_decide",decision,worker:true)}
        let decisionID = uuid()
        let accepted = try first(media("media_decide",decision,command:decisionID)["decisions"])
        XCTAssertEqual(accepted["winner_id"] as? String,ids[1])
        XCTAssertEqual(accepted["origin"] as? String,"human_ui")
        trace["first_decision"] = accepted["disposition"]
        let cursor = try media("media_decision_list",["round_id":roundID,"limit":1],worker:true)
        XCTAssertEqual(try first(cursor["rows"])["id"] as? String,accepted["id"] as? String)
        decision["disposition"] = "changes_requested"
        entry = try first(decision["items"])
        entry["expected_revision"] = try publishedItem(itemID,round:round)["revision"]
        entry["winner_id"] = nil
        entry["none_fit"] = true
        decision["items"] = [entry]
        let changes = try first(media("media_decide",decision)["decisions"])
        let continued = try media("media_decision_list",["round_id":roundID,"limit":1,"cursor":cursor["next_cursor"]!],worker:true)
        XCTAssertEqual(try first(continued["rows"])["id"] as? String,changes["id"] as? String)
        var follow = try observed(round,worker:true)
        follow["items"] = [["item_id":itemID,"expected_revision":try publishedItem(itemID,round:round)["revision"]!,
            "decision_id":changes["id"]!]]
        follow["reason"] = "Improve the same approved scope"
        let links = try media("media_follow_up_record",follow,worker:true)
        let link = try first(links["links"])
        trace["changes_follow_up"] = link["state"]
        let reused = try media("media_follow_up_record",follow,worker:true)
        XCTAssertEqual((reused["reused_link_ids"] as? [String])?.first,link["id"] as? String)
        let ownerObserved = try observed(round)
        follow["reason"] = nil
        follow["observed_context_token"] = ownerObserved["observed_context_token"]
        trace["withdraw_linked"] = try refused {try media("media_decision_withdraw",follow)}

        var replayDecision = decision
        replayDecision["disposition"] = "changes_requested"
        let archived = try cancel(round)
        let deletion = ["round_id":roundID,"expected_revision":archived["revision"]!,"reason":"Remove the exact closed round"] as JSON
        router.mediaRoundDeletionPreparationProbe = { [router] in
            try router.dbQueue.writeWithoutTransaction {db in
                try db.execute(sql:"UPDATE records SET data=json_set(data,'$.title','Intervening exact edit') WHERE id=?",arguments:[roundID])
            }
        }
        defer { router.mediaRoundDeletionPreparationProbe = nil }
        trace["fence_conflict"] = try refused {try media("media_round_delete",deletion)}
        router.mediaRoundDeletionPreparationProbe = nil
        let deleteID = uuid()
        let deleted = try media("media_round_delete",deletion,command:deleteID)
        XCTAssertEqual(deleted["deleted"] as? Bool,true)
        XCTAssertEqual(try media("media_round_delete",deletion,command:deleteID)["byte_deletion_receipt_id"] as? String,
            deleted["byte_deletion_receipt_id"] as? String)
        let status = try media("media_round_deletion_get",["round_id":roundID],worker:true)
        XCTAssertEqual(status["byte_deletion_receipt_id"] as? String,deleted["byte_deletion_receipt_id"] as? String)
        // Use the original acceptance intent when checking its retired receipt.
        replayDecision["disposition"] = "accepted"
        let acceptedEntry: JSON = ["item_id":itemID,"expected_revision":exact["revision"]!,
            "target_id":target["id"]!,"review_basis_signature":target["review_basis_signature"]!,"winner_id":ids[1]]
        replayDecision["items"] = [acceptedEntry]
        trace["retired_command"] = try refused {try media("media_decide",replayDecision,command:decisionID)}
        trace["round_absent"] = try refused {try media("media_decision_list",["round_id":roundID],worker:true)}
        trace["keep_original"] = try protectedTake()
        return trace
    }

    private func call(_ method: String, _ args: JSON, _ caller: Caller? = nil) throws -> JSON {
        var payload = args
        payload["project_id"] = project
        if !CommandRouter.readMethods.contains(method) { payload["command_id"] = uuid() }
        let reply = try router.handle(method: method, params: payload, caller: caller ?? owner)
        return try XCTUnwrap(reply["data"] as? JSON, method)
    }

    private func agent(_ name: String) throws -> Caller {
        let session = uuid(), domain = "fixture-\(name)"
        _ = try call("session_register", ["session_id": session, "installation": domain,
            "execution_domain": domain, "provider": "codex", "role": "worker",
            "label": name, "workspace": workspace.path])
        return Caller(role: "worker", installation: domain, projectIDs: [project],
            sessionID: session, workspace: workspace.path, executionDomain: domain)
    }

    func linkedResults() throws -> JSON {
        let epic = try call("epic_create", ["name": "Linked results"])
        let firstTask = try call("task_create", ["title": "Round destination", "brief": "Synthetic results", "epic_id": epic["id"]!])
        let secondTask = try call("task_create", ["title": "Item destination", "brief": "Synthetic results", "epic_id": epic["id"]!])
        let firstID = try XCTUnwrap(firstTask["id"] as? String)
        let secondID = try XCTUnwrap(secondTask["id"] as? String)
        let holder = try agent("result holder")
        let ready = try call("task_edit", ["task_id": firstID, "expected_revision": firstTask["revision"]!,
                                           "patch": ["readiness": "ready"]])
        _ = try call("work_claim", ["task_id": firstID, "expected_revision": ready["revision"]!], holder)
        let type = try makeType(slot: "text", layout: "text_compare")
        let round = try media("media_round_create", ["type_id": type["id"]!, "task_id": firstID,
                                                    "title": "Linked results"])
        let roundID = try XCTUnwrap(round["id"] as? String)
        let items = try ["First selection", "Second selection"].map { title in
            try media("media_item_create", ["round_id": roundID, "title": title,
                "candidates": [["slots": [["slot_id": "text", "text": "Synthetic candidate"]]]]])
        }
        let second = try XCTUnwrap(items[1]["id"] as? String)
        _ = try media("media_item_link_task", ["round_id": roundID, "item_id": second,
            "expected_revision": items[1]["revision"]!, "task_id": secondID])
        _ = try media("media_round_publish", publication(round))
        var decisions = try observed(round)
        decisions["disposition"] = "accepted"
        decisions["items"] = try items.map { item in
            let itemID = try XCTUnwrap(item["id"] as? String)
            let current = try publishedItem(itemID, round: round)
            let target = try XCTUnwrap(current["target"] as? JSON)
            let candidates = try XCTUnwrap(target["candidate_ids"] as? [String])
            return ["item_id": itemID, "expected_revision": current["revision"]!, "target_id": target["id"]!,
                    "review_basis_signature": target["review_basis_signature"]!, "winner_id": try XCTUnwrap(candidates.first)]
        }
        let accepted = try media("media_decide", decisions)
        func sendResult() throws -> JSON {
            let current = try media("media_round_header", ["round_id": roundID])
            return try media("media_round_send_result", ["round_id": roundID, "expected_revision": current["revision"]!])
        }
        let sent = try sendResult()
        let rows = try XCTUnwrap(sent["sends"] as? [JSON])
        XCTAssertEqual(rows.count, 2)
        let initial = try router.dbQueue.read { db in
            try [(firstID, "First selection", "Second selection"), (secondID, "Second selection", "First selection")]
                .map { id, own, other -> JSON in
                    let row = try XCTUnwrap(rows.first { $0["task_id"] as? String == id })
                    let message = try router.record(db, XCTUnwrap(row["message_id"] as? String), type: "message")
                    let body = try XCTUnwrap(message["body"] as? String)
                    let recipients = try XCTUnwrap(row["recipients"] as? [JSON])
                    XCTAssertEqual(recipients.compactMap { $0["session_id"] as? String },
                                   id == firstID ? [holder.sessionID!] : [])
                    return ["state": row["delivery_state"]!, "items": row["item_count"]!,
                            "own_only": body.contains(own) && !body.contains(other),
                            "owner_origin": message["origin"] as? String == "human_ui"]
                }
        }
        let repeated = try refused { try sendResult() }
        let current = try publishedItem(second, round: round)
        _ = try media("media_item_link_task", ["round_id": roundID, "item_id": second,
            "expected_revision": current["revision"]!, "task_id": NSNull()])
        let decision = try XCTUnwrap((accepted["decisions"] as? [JSON])?.first { $0["item_id"] as? String == second })
        var withdraw = try observed(round)
        withdraw["items"] = [["item_id": second, "expected_revision": try publishedItem(second, round: round)["revision"]!,
                              "decision_id": decision["id"]!]]
        _ = try media("media_decision_withdraw", withdraw)
        let update = try sendResult()
        let changes = try XCTUnwrap(update["sends"] as? [JSON])
        let changed = try XCTUnwrap(changes.first)
        XCTAssertEqual(changes.count, 1)
        XCTAssertEqual(changed["task_id"] as? String, secondID)
        let changedBody = try router.dbQueue.read { db in
            let message = try router.record(db, XCTUnwrap(changed["message_id"] as? String), type: "message")
            return try XCTUnwrap(message["body"] as? String)
        }
        return ["initial": initial, "changed_only_initial": sent["changed_only"]!, "repeat": repeated,
                "changed_only_after_withdrawal": update["changed_only"]!,
                "withdrawn_text": changedBody.contains("Second selection: Pending — decision withdrawn")]
    }

    func terminalWarning(_ transition: String) throws -> JSON {
        router.configureCommandOperations(on: DispatchQueue(label: "checklist.3i.terminal"))
        func assign(_ task: String, to lead: Caller, as name: String) throws {
            let group = try call("triage_orchestrate", ["action": "start", "name": name], lead)
            _ = try call("group_membership", ["action": "add", "group_id": group["id"]!, "task_id": task,
                                               "expected_revision": group["revision"]!], lead)
        }
        func status(_ category: String) throws -> JSON {
            try router.dbQueue.read { try router.status($0, project, category) }
        }
        func remap(_ tasks: [String], from name: String, to category: String) throws {
            let source = try call("status_create", ["name": name, "category": category])
            let target = try status(category)
            var revisions: [String: Int] = [:]
            try router.dbQueue.writeWithoutTransaction { db in
                try router.withValidatedDomainTransaction(db) {
                    for task in tasks {
                        var row = try router.record(db, task, type: "task")
                        row["status_id"] = source["id"]
                        try router.save(db, row, type: "task")
                        revisions[task] = try XCTUnwrap(row["revision"] as? Int)
                    }
                    return .commit
                }
            }
            let accepted = try call("status_retire", ["status_id": source["id"]!,
                "expected_revision": source["revision"]!, "remap_target_status_id": target["id"]!,
                "expected_task_revisions": revisions])
            let operation = try XCTUnwrap(accepted["operation_id"] as? String)
            let deadline = ProcessInfo.processInfo.systemUptime + 10
            while ProcessInfo.processInfo.systemUptime < deadline {
                let result = try call("operation_get", ["operation_id": operation])
                if result["state"] as? String == "succeeded" { return }
                if result["state"] as? String == "failed" {
                    throw CoreError("FIXTURE_REMAP", "Swift status remap failed")
                }
                Thread.sleep(forTimeInterval: 0.01)
            }
            throw CoreError("FIXTURE_TIMEOUT", "Swift status remap did not finish")
        }
        let type = try makeType(slot: "text", layout: "text_compare")
        let epic = try call("epic_create", ["name": "Terminal warnings"])
        func createTicket(_ title: String) throws -> JSON {
            try call("task_create", ["title": title, "epic_id": epic["id"]!])
        }
        let task = try createTicket("Terminal case")
        let taskID = try XCTUnwrap(task["id"] as? String)
        let round = try media("media_round_create", ["type_id": type["id"]!, "task_id": taskID,
                                                    "title": "Synthetic linked media"])
        let roundID = try XCTUnwrap(round["id"] as? String)
        var targets = [taskID]
        var recipients: [String: String] = [:]
        func linkedItem(_ title: String) throws -> String {
            let other = try createTicket(title)
            let otherID = try XCTUnwrap(other["id"] as? String)
            targets.append(otherID)
            let item = try media("media_item_create", ["round_id": roundID, "title": "Linked item",
                "candidates": [["slots": [["slot_id": "text", "text": "Synthetic candidate"]]]]])
            _ = try media("media_item_link_task", ["round_id": roundID, "item_id": item["id"]!,
                                                   "task_id": otherID, "expected_revision": item["revision"]!])
            return otherID
        }
        let fragment: String
        switch transition {
        case "canceled":
            _ = try linkedItem("Unorchestrated linked task")
            let current = try agent("current lead")
            try assign(taskID, to: current, as: "Synthetic lead")
            recipients[taskID] = current.sessionID
            let status = try status("canceled")
            let currentTask = try router.dbQueue.read { try router.record($0, taskID, type: "task") }
            let changed = try call("task_transition", ["task_id": taskID, "target_status_id": status["id"]!,
                "reason": "Synthetic cancellation", "expected_revision": currentTask["revision"]!])
            XCTAssertEqual(changed["status_id"] as? String, status["id"] as? String)
            fragment = "is canceled; change its ticket links"
        case "superseded":
            let canonical = try createTicket("Canonical case")
            let changed = try call("task_link", ["task_id": taskID, "target_task_id": canonical["id"]!,
                "action": "add", "relation": "duplicate_of", "expected_revision": task["revision"]!])
            XCTAssertEqual((changed["task"] as? JSON)?["disposition"] as? String, "superseded")
            fragment = "is superseded; change its ticket links"
        case "historical-canceled":
            try remap([taskID], from: "Former canceled", to: "canceled")
            fragment = "is canceled; change its ticket links"
        default:
            let stale = try linkedItem("Former orchestrator with a new generation")
            let last = try linkedItem("Last done")
            let current = try agent("current lead")
            let staleLead = try agent("former lead")
            let staleSession = try XCTUnwrap(staleLead.sessionID)
            try assign(taskID, to: current, as: "Current generation lead")
            try assign(stale, to: staleLead, as: "Former generation lead")
            recipients[taskID] = current.sessionID
            try remap([taskID, stale], from: "Earlier done", to: "done")
            try router.dbQueue.writeWithoutTransaction { db in
                try router.withValidatedDomainTransaction(db) {
                    XCTAssertTrue(try router.records(db, type: "message", project: project).isEmpty)
                    var row = try router.record(db, staleSession, type: "session")
                    row["authorization_generation"] = uuid()
                    try router.save(db, router.revised(row), type: "session")
                    return .commit
                }
            }
            try remap([last], from: "Last done", to: "done")
            fragment = "has 2 undecided items; it stays open"
        }
        return try router.dbQueue.read { db in
            let stored = try router.record(db, roundID, type: "media_round")
            let messages = try router.records(db, type: "message", project: project)
            let deliveries = try router.records(db, type: "delivery", project: project)
            let routed = try targets.map { task in
                let notes = messages.filter { $0["task_id"] as? String == task }
                XCTAssertEqual(notes.count, 1)
                let note = try XCTUnwrap(notes.first)
                let copies = deliveries.filter { $0["message_id"] as? String == note["id"] as? String }
                return [
                    "notice": (note["body"] as? String)?.contains(fragment) == true,
                    "system": note["origin"] as? String == "system", "pickup": note["pickup_pending"] as? Bool == true,
                    "roles": try copies.map { copy in
                        XCTAssertEqual(copy["recipient_session_id"] as? String, recipients[task])
                        XCTAssertEqual(copy["state"] as? String, "queued")
                        return try XCTUnwrap(copy["recipient_role"] as? String)
                    },
                ] as JSON
            }
            XCTAssertEqual(deliveries.count, routed.reduce(0) { $0 + (($1["roles"] as? [String])?.count ?? 0) })
            return ["round": try XCTUnwrap(stored["state"]), "warnings": routed]
        }
    }

    func runBulk() throws -> JSON {
        let type = try makeType(slot:"text",layout:"text_compare")
        let round = try media("media_round_create",["type_id":type["id"]!,"title":"Frozen choices"])
        let ids = try ["First take","Second take","Unselected take"].map { title in
            let item = try media("media_item_create",["round_id":round["id"]!,"title":title,
                "candidates":[["slots":[["slot_id":"text","text":title]]]]])
            return try XCTUnwrap(item["id"] as? String)
        }
        _ = try media("media_round_publish",publication(round))
        var request = try observed(round)
        request["disposition"] = "accepted"
        let frozen = try [bulkEntry(ids[1],round:round),bulkEntry(ids[0],round:round)]
        request["items"] = frozen
        let prepareCommand = uuid()
        let operation = try media("media_bulk_prepare",request,command:prepareCommand)
        XCTAssertEqual(try jsonString(bulkReplay(media("media_bulk_prepare",request,command:prepareCommand))),
            try jsonString(operation))
        let original = try first(operation["chunks"])
        let arguments: JSON = ["operation_id":operation["id"]!,"chunk_id":original["id"]!]
        let exact = try XCTUnwrap(original["command_id"] as? String)
        var trace: JSON = [:]
        trace["frozen_order"] = try jsonString(operation["selection"] as? [JSON] ?? []) == jsonString(frozen)
            && jsonString(original["items"] as? [JSON] ?? []) == jsonString(frozen)
            && operation["selected_item_ids"] as? [String] == [ids[1],ids[0]]
            && operation["uncommitted_item_ids"] as? [String] == [ids[1],ids[0]]
        trace["different_uuid"] = try refused {try media("media_bulk_apply",arguments)}

        var later = request
        later["disposition"] = "needs_look"
        var changed = frozen[1]
        changed["winner_id"] = nil
        later["items"] = [changed]
        let intervention = try first(media("media_decide",later)["decisions"])
        let failed = try media("media_bulk_apply",arguments,command:exact)
        let failedChunk = try XCTUnwrap(failed["chunk"] as? JSON)
        trace["failed_chunk"] = (failedChunk["error"] as? JSON)?["code"]
        XCTAssertEqual(failedChunk["state"] as? String,"failed")
        XCTAssertEqual(failedChunk["failed_item_ids"] as? [String],[ids[1],ids[0]])
        XCTAssertEqual((failed["decisions"] as? [JSON])?.count,0)
        XCTAssertNil(try publishedItem(ids[1],round:round)["last_decision_id"] as? String)
        XCTAssertEqual(try publishedItem(ids[0],round:round)["last_decision_id"] as? String,
            intervention["id"] as? String)
        let failedView = try media("media_bulk_get",["operation_id":operation["id"]!])
        XCTAssertEqual(failedView["failed_item_ids"] as? [String],[ids[1],ids[0]])
        XCTAssertEqual(try jsonString(first(failedView["chunk_results"])["receipt"] as? JSON ?? [:]),
            try jsonString(failedChunk))

        request["items"] = try [frozen[0],bulkEntry(ids[0],round:round)]
        request["supersedes_operation_id"] = operation["id"]
        var partial = request
        partial["items"] = [frozen[0]]
        trace["partial_refresh"] = try refused {try media("media_bulk_prepare",partial)}
        let refreshed = try media("media_bulk_prepare",request)
        let superseded = try media("media_bulk_get",["operation_id":operation["id"]!])
        XCTAssertEqual(superseded["superseded_item_ids"] as? [String],[ids[1],ids[0]])
        XCTAssertEqual(try jsonString(first(superseded["chunk_results"])["receipt"] as? JSON ?? [:]),
            try jsonString(failedChunk))
        trace["failed_replay"] = try jsonString(bulkReplay(media("media_bulk_apply",arguments,command:exact))) == jsonString(failed)
        let newChunk = try first(refreshed["chunks"])
        let refreshedArgs: JSON = ["operation_id":refreshed["id"]!,"chunk_id":newChunk["id"]!]
        let refreshedCommand = try XCTUnwrap(newChunk["command_id"] as? String)
        let committed = try media("media_bulk_apply",refreshedArgs,command:refreshedCommand)
        let committedChunk = try XCTUnwrap(committed["chunk"] as? JSON)
        trace["refreshed"] = committedChunk["state"]
        XCTAssertEqual(committedChunk["committed_item_ids"] as? [String],[ids[1],ids[0]])
        let decisions = try XCTUnwrap(committed["decisions"] as? [JSON])
        XCTAssertEqual(decisions.count,2)
        XCTAssertEqual(decisions[1]["bulk_operation_id"] as? String,refreshed["id"] as? String)
        XCTAssertEqual(decisions[1]["bulk_chunk_id"] as? String,newChunk["id"] as? String)
        XCTAssertEqual(decisions[1]["bulk_command_id"] as? String,refreshedCommand)
        request["items"] = try [bulkEntry(ids[1],round:round),bulkEntry(ids[0],round:round)]
        request["supersedes_operation_id"] = refreshed["id"]
        XCTAssertEqual(try refused {try media("media_bulk_prepare",request)},"MEDIA_BULK_COMMITTED")

        var reversal = try bulkEntry(ids[0],round:round)
        reversal["winner_id"] = nil
        later["items"] = [reversal]
        let reversed = try first(media("media_decide",later)["decisions"])
        trace["successful_replay_preserved_reversal"] =
            try jsonString(bulkReplay(media("media_bulk_apply",refreshedArgs,command:refreshedCommand))) == jsonString(committed)
            && publishedItem(ids[0],round:round)["last_decision_id"] as? String == reversed["id"] as? String

        request["supersedes_operation_id"] = nil
        request["items"] = try [bulkEntry(ids[2],round:round)]
        let pending = try media("media_bulk_prepare",request)
        request["supersedes_operation_id"] = pending["id"]
        _ = try media("media_bulk_prepare",request)
        let old = try first(pending["chunks"])
        let oldCommand = try XCTUnwrap(old["command_id"] as? String)
        trace["old_uncommitted"] = try refused {try media("media_bulk_apply",
            ["operation_id":pending["id"]!,"chunk_id":old["id"]!],command:oldCommand)}
        trace["omitted_pending"] = try publishedItem(ids[2],round:round)["last_decision_id"] as? String == nil
        return trace
    }

    private func bulkEntry(_ itemID: String,round: JSON) throws -> JSON {
        let current = try publishedItem(itemID,round:round)
        let target = try XCTUnwrap(current["target"] as? JSON)
        let winner = try XCTUnwrap((target["candidate_ids"] as? [String])?.first)
        return ["item_id":itemID,"expected_revision":current["revision"]!,"target_id":target["id"]!,
            "review_basis_signature":target["review_basis_signature"]!,"winner_id":winner]
    }

    private func bulkReplay(_ response: JSON) -> JSON {
        var receipt = response
        XCTAssertEqual(receipt.removeValue(forKey:"replayed") as? Bool,true)
        return receipt
    }

    func runSuccessor() throws -> JSON {
        let type = try makeType(slot:"text",layout:"text_compare")
        let round = try media("media_round_create",["type_id":type["id"]!,"title":"Predecessor"])
        func makeItem(_ title: String) throws -> JSON {
            try media("media_item_create",["round_id":round["id"]!,"title":title,
                "candidates":[["slots":[["slot_id":"text","text":title]]]]])
        }
        let item = try makeItem("Reviewed source")
        let omitted = try makeItem("Unpublished source")
        let itemID = try XCTUnwrap(item["id"] as? String)
        var publish = try publication(round)
        publish["items"] = (publish["items"] as? [JSON])?.filter { $0["item_id"] as? String == itemID }
        _ = try media("media_round_publish",publish)
        var accept = try observed(round)
        accept["disposition"] = "accepted"
        accept["items"] = [try bulkEntry(itemID,round:round)]
        let decision = try first(media("media_decide",accept)["decisions"])
        let source = try publishedItem(itemID,round:round)
        let sourceTarget = try XCTUnwrap(source["target"] as? JSON)

        func request(worker: Bool = false) throws -> JSON {
            var args = try observed(round,worker:worker)
            args["source_round_id"] = args.removeValue(forKey:"round_id")
            args["title"] = "Successor"
            args["items"] = [["item_id":itemID,"carry_decision_id":decision["id"]!]]
            return args
        }
        func outcome(_ result: JSON) throws -> JSON {
            let successor = try XCTUnwrap(result["successor"] as? JSON)
            XCTAssertEqual((successor["items"] as? [JSON])?.count,1)
            return try first(successor["items"])
        }
        func countSuccessors() throws -> Int {
            try router.dbQueue.read { db in
                try router.records(db,type:"media_round",project:project).filter {
                    $0["predecessor_round_id"] as? String == round["id"] as? String
                }.count
            }
        }
        func carry(_ result: JSON,session: String?) throws -> JSON {
            let row = try outcome(result)
            XCTAssertEqual(row["carried"] as? Bool,true)
            let targetID = try XCTUnwrap(row["target_id"] as? String)
            let decisionID = try XCTUnwrap(row["decision_id"] as? String)
            return try router.dbQueue.read { db in
                let target = try router.scoped(db,targetID,project,type:"media_item_target")
                XCTAssertNotEqual(targetID,sourceTarget["id"] as? String)
                XCTAssertEqual(target["candidate_ids"] as? [String],sourceTarget["candidate_ids"] as? [String])
                XCTAssertEqual(target["review_basis_signature"] as? String,sourceTarget["review_basis_signature"] as? String)
                let carried = try router.scoped(db,decisionID,project,type:"media_owner_decision")
                XCTAssertEqual(carried["carried_from_decision_id"] as? String,decision["id"] as? String)
                XCTAssertEqual(carried["winner_id"] as? String,decision["winner_id"] as? String)
                if let session { XCTAssertEqual(carried["author_session_id"] as? String,session) }
                return carried
            }
        }

        let ownerRequest = try request()
        var invalid = ownerRequest
        invalid["items"] = (ownerRequest["items"] as? [JSON] ?? []) + [["item_id":omitted["id"]!]]
        let atomicRefusal = try refused { try media("media_round_successor",invalid) }
        XCTAssertEqual(try countSuccessors(),0)
        let workerRequest = try request(worker:true)
        let workerGate = try refused { try media("media_round_successor",workerRequest,worker:true) }

        let command = uuid()
        let ownerDraft = try media("media_round_successor",ownerRequest,command:command)
        XCTAssertEqual(ownerDraft["state"] as? String,"draft")
        XCTAssertEqual(ownerDraft["predecessor_manifest_id"] as? String,ownerRequest["manifest_id"] as? String)
        let ownerDecision = try carry(ownerDraft,session:nil)
        var withdraw = try observed(round)
        withdraw["items"] = [["item_id":itemID,"expected_revision":source["revision"]!,"decision_id":decision["id"]!]]
        let withdrawal = try refused { try media("media_decision_withdraw",withdraw) }

        try router.dbQueue.write { db in
            var record = try router.record(db,project,type:"project")
            var policy = record["policy"] as? JSON ?? [:]
            policy["agent_rule_changes"] = "allowed"
            record["policy"] = policy
            try router.save(db,record,type:"project")
        }
        let workerDraft = try media("media_round_successor",workerRequest,worker:true)
        let workerDecision = try carry(workerDraft,session:worker.sessionID)
        XCTAssertEqual(try media("media_round_finish",observed(round))["state"] as? String,"closed")
        var replay = try media("media_round_successor",ownerRequest,command:command)
        replay["replayed"] = nil
        let sameReplay = try jsonString(replay) == jsonString(ownerDraft)
        XCTAssertEqual(try countSuccessors(),2)

        _ = try media("media_context_approve",["kind":"direction","type_id":type["id"]!,
            "body":"Change the context of future comparisons"])
        let changed = try media("media_round_successor",request())
        let changedOutcome = try outcome(changed)
        XCTAssertEqual(changedOutcome["carried"] as? Bool,false)
        let changedItem = try first(changed["items"])
        XCTAssertEqual(changedItem["stale_predecessor_decision_id"] as? String,decision["id"] as? String)
        XCTAssertNil(changedItem["last_decision_id"])
        let changedTarget = try XCTUnwrap(changedItem["draft_target"] as? JSON)
        XCTAssertEqual(changedTarget["candidate_ids"] as? [String],sourceTarget["candidate_ids"] as? [String])
        XCTAssertNotEqual(changedTarget["review_basis_signature"] as? String,sourceTarget["review_basis_signature"] as? String)
        XCTAssertEqual(try countSuccessors(),3)
        let ownerOutcome = try outcome(ownerDraft)
        return ["atomic_refusal":atomicRefusal,"worker_gate":workerGate,
            "same_basis_carried":ownerOutcome["carried"]!,"same_id_replay":sameReplay,
            "owner_origin":ownerDecision["origin"]!,"worker_origin":workerDecision["origin"]!,
            "withdrawal":withdrawal,"changed_basis_reason":changedOutcome["reason"]!]
    }

    private func protectedTake() throws -> String {
        let type = try makeType(slot:"image",layout:"image_compare")
        let round = try media("media_round_create",["type_id":type["id"]!,"title":"Kept original"])
        let file = workspace.appendingPathComponent("fixture.png")
        let bytes = try XCTUnwrap(Data(base64Encoded:"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="))
        try bytes.write(to:file,options:.withoutOverwriting)
        let preview = try media("media_intake_preview",["round_id":round["id"]!,"sources":[["path":file.path]]],worker:true)
        let plan = try XCTUnwrap(preview["plan"] as? JSON)
        let confirmed = try media("media_intake_confirm",["intake_id":preview["id"]!,"expected_revision":preview["revision"]!,
            "plan_id":preview["plan_id"]!,"plan_digest":plan["digest"]!],worker:true)
        _ = try media("media_intake_capture",["intake_id":confirmed["id"]!,"expected_revision":confirmed["revision"]!,
            "plan_id":confirmed["plan_id"]!,"row_ids":confirmed["remaining_row_ids"]!],worker:true)
        let original = try router.dbQueue.write {db -> String in
            var attachment = try XCTUnwrap(router.records(db,type:"attachment",project:project).first)
            let path = try XCTUnwrap(router.ownerManagedPathProjection(attachment,caller:owner)["path"] as? String)
            attachment["keep_original"] = true
            try router.save(db,router.revised(attachment),type:"attachment")
            return path
        }
        let closed = try cancel(round)
        let result = try media("media_round_delete",["round_id":round["id"]!,
            "expected_revision":closed["revision"]!,"reason":"Retire the protected take"])
        let files = try XCTUnwrap(result["files"] as? [JSON])
        let kept = try XCTUnwrap(files.first { $0["representation"] as? String == "original" })
        XCTAssertTrue((kept["reasons"] as? [String])?.contains("keep_original") == true)
        XCTAssertEqual(try Data(contentsOf:URL(fileURLWithPath:original)),bytes)
        return try XCTUnwrap(kept["status"] as? String)
    }

    private func cancel(_ round: JSON) throws -> JSON {
        let header = try media("media_round_header",["round_id":round["id"]!])
        return try media("media_round_cancel",["round_id":round["id"]!,"expected_revision":header["revision"]!,"reason":"Close synthetic review"])
    }

    private func publishedItem(_ itemID: String,round: JSON) throws -> JSON {
        try router.dbQueue.read {db in
            var item = try router.scoped(db,itemID,project,type:"media_item")
            let header = try router.scoped(db,XCTUnwrap(round["id"] as? String),project,type:"media_round")
            let manifest = try router.scoped(db,XCTUnwrap(header["manifest_id"] as? String),project,type:"media_round_manifest")
            let member = try XCTUnwrap((manifest["items"] as? [JSON])?.first {$0["item_id"] as? String == itemID})
            item["target"] = try router.scoped(db,XCTUnwrap(member["target_id"] as? String),project,type:"media_item_target")
            return item
        }
    }

    private func observed(_ round: JSON,worker: Bool = false) throws -> JSON {
        let head = try media(worker ? "media_round_get" : "media_round_header",["round_id":round["id"]!],worker:worker)
        let manifest = try router.dbQueue.read {db in
            let row = try router.scoped(db,XCTUnwrap(round["id"] as? String),project,type:"media_round")
            return try router.scoped(db,XCTUnwrap(row["manifest_id"] as? String),project,type:"media_round_manifest")
        }
        return ["round_id":round["id"]!,"expected_revision":head["revision"]!,
            "observed_context_token":head["observed_context_token"]!,"manifest_id":manifest["id"]!,
            "manifest_digest":manifest["digest"]!]
    }

    private func publication(_ round: JSON) throws -> JSON {
        let preview = try media("media_publication_preview",["round_id":round["id"]!])
        let head = try XCTUnwrap(preview["round"] as? JSON)
        let fields = Set(["item_id","expected_revision","target_id","review_basis_signature"])
        let rows = try XCTUnwrap(preview["items"] as? [JSON]).map { $0.filter { fields.contains($0.key) } }
        return ["round_id":round["id"]!,"expected_revision":head["revision"]!,
            "observed_context_token":head["observed_context_token"]!,"items":rows]
    }

    private func makeType(slot: String,layout: String,reviewInDraft: Bool = false) throws -> JSON {
        var presentation: JSON = ["kind":layout,"primary_slot_id":slot]
        if reviewInDraft {presentation["review_in_draft"] = true}
        let schema: JSON = ["schema_version":1,"id":"fixture","name":"Media",
            "slots":[["id":slot,"kind":slot,"required":true]],
            "layout":presentation,"max_candidates":4]
        let type = try media("media_type_create",["title":"Fixture " + slot,"schema":schema])
        let current = try router.executeMediaCommand(method:"media_type_get",params:["project_id":project,"type_id":type["id"]!],caller:owner)
        return try media("media_type_adopt",["type_id":type["id"]!,"type_revision_id":current["draft_revision_id"]!,
            "expected_revision":current["revision"]!,"observed_type_token":current["observed_type_token"]!])
    }

    private func media(_ method: String,_ args: JSON,worker isWorker: Bool = false,command: String = uuid()) throws -> JSON {
        var body = args
        body["project_id"] = project
        if !CommandRouter.mediaWorkerReads.contains(method) && !CommandRouter.mediaOwnerReads.contains(method) {
            body["command_id"] = command
        }
        if isWorker {
            return try router.executeMediaWorkerChannel(method:method,params:body,caller:worker)
        }
        return try router.executeMediaOwnerChannel(method:method,params:body,caller:owner)
    }

    private func refused(_ action: () throws -> JSON) throws -> String {
        do {
            _ = try action()
            XCTFail("Expected refusal")
            return "unexpected success"
        } catch let error as CoreError {
            return error.code
        }
    }

    private func first(_ rows: Any?) throws -> JSON {
        try XCTUnwrap((rows as? [JSON])?.first)
    }
}
