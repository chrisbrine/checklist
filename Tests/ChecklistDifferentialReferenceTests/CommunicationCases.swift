import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class CommunicationCases: XCTestCase {
    func testPreparedMentions() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3I_MENTIONS_RUN"] else {
            throw XCTSkip("Run through the 3I Swift reference")
        }
        let root = URL(fileURLWithPath: path, isDirectory: true)
        let fixture = try CommunicationReference(root)
        defer { try? fixture.router.closeStore() }
        let trace = try fixture.preparedMentions()
        try JSONSerialization.data(withJSONObject: trace, options: [.sortedKeys])
            .write(to: root.appendingPathComponent("observed.json"), options: .withoutOverwriting)
    }

    func test3E() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3E_RUN"] else {
            throw XCTSkip("Run with a disposable 3E fixture directory")
        }
        let root = URL(fileURLWithPath: path, isDirectory: true)
        let expected = try XCTUnwrap(JSONSerialization.jsonObject(
            with: Data(contentsOf: root.appendingPathComponent("scenarios.json"))) as? JSON)
        let selected = ProcessInfo.processInfo.environment["CHECKLIST_3E_CASE"]
        var results: JSON = [:]
        for name in expected.keys.sorted() where selected == nil || selected == name {
            let fixture = try CommunicationReference(root.appendingPathComponent(name, isDirectory: true))
            defer { try? fixture.router.closeStore() }
            let actual = try fixture.observe(name, in: root)
            XCTAssertEqual(try jsonString(actual), try jsonString(try XCTUnwrap(expected[name])), name)
            results[name] = actual
        }
        XCTAssertFalse(results.isEmpty)
        try JSONSerialization.data(withJSONObject: results, options: [.sortedKeys])
            .write(to: root.appendingPathComponent("observed.json"), options: .withoutOverwriting)
    }
}

private final class CommunicationReference: @unchecked Sendable {
    let router: CommandRouter
    let workspace: URL
    let owner = Caller(role: "owner", installation: "fixture-owner", projectIDs: [])
    let project: String
    let epic: String

    init(_ root: URL) throws {
        let workspace = root.appendingPathComponent("workspace", isDirectory: true)
        let store = root.appendingPathComponent("store", isDirectory: true)
        try FileManager.default.createDirectory(at: workspace, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: store, withIntermediateDirectories: false)
        router = try CommandRouter(root: store)
        let created = try router.handle(method: "project_create", params: [
            "name": "Communication fixture", "key_prefix": "CF", "root_path": workspace.path, "command_id": uuid()
        ], caller: owner)
        let registered = try XCTUnwrap(created["data"] as? JSON)
        project = try XCTUnwrap(registered["id"] as? String)
        self.workspace = URL(fileURLWithPath: try XCTUnwrap(registered["root_path"] as? String), isDirectory: true)
        let group = try router.handle(method: "epic_create", params: [
            "project_id": project, "name": "Communication", "command_id": uuid()
        ], caller: owner)
        epic = try XCTUnwrap((group["data"] as? JSON)?["id"] as? String)
    }

    func command(_ method: String, _ fields: JSON, _ caller: Caller? = nil, in projectID: String? = nil) throws -> JSON {
        var args = fields
        args["project_id"] = projectID ?? project
        if !CommandRouter.readMethods.contains(method) { args["command_id"] = uuid() }
        let result = try router.handle(method: method, params: args, caller: caller ?? owner)
        if let error = result["error"] as? JSON {
            throw CoreError(error["code"] as? String ?? "UNKNOWN", error["message"] as? String ?? "")
        }
        return try XCTUnwrap(result["data"] as? JSON, method)
    }

    func refusal(_ command: () throws -> JSON) throws -> String {
        do { _ = try command() }
        catch let error as CoreError { return error.code }
        XCTFail("Expected refusal")
        return "UNEXPECTED_SUCCESS"
    }

    func worker(_ role: String, label: String? = nil) throws -> Caller {
        let sid = uuid()
        let installation = "fixture-\(role)"
        let domain = "codex:\(installation)"
        var fields: JSON = ["session_id": sid, "installation": installation,
            "provider": "codex", "role": "worker", "workspace": workspace.path, "execution_domain": domain]
        fields["label"] = label
        _ = try command("session_register", fields)
        return Caller(role: "worker", installation: installation, projectIDs: [project],
                      sessionID: sid, workspace: workspace.path, executionDomain: domain)
    }

    func task(_ label: String) throws -> JSON {
        let task = try command("task_create", ["title": label, "brief": "Synthetic work", "epic_id": epic])
        return try command("task_edit", ["task_id": id(task), "expected_revision": task["revision"]!,
            "patch": ["readiness": "ready"]])
    }

    func id(_ record: JSON) -> String { record["id"] as! String }

    func preparedMentions() throws -> JSON {
        let sender = try worker("mention-sender")
        let target = try worker("mention-target", label: "Target worker")
        _ = try worker("mention-duplicate", label: "Target worker")
        let taskID = id(try task("Ordinary mention fixture"))
        let body = "Préface @{Target worker} `@literal`"
        var note: JSON = ["task_id": taskID, "body": body]
        let literal = try command("message_mentions_prepare", [
            "task_id": taskID, "body": "mail@example.org \\@escaped `@literal`\n~~~\n@literal\n~~~\n@ze\u{301}"
        ], sender)
        let literalTokens = try XCTUnwrap(literal["tokens"] as? [JSON])
        XCTAssertEqual(literalTokens.count, 1)
        let rawRefusal = try refusal { try command("message_send", note, sender) }
        let ambiguous = try command("message_mentions_prepare", note, sender)
        let tokens = try XCTUnwrap(ambiguous["tokens"] as? [JSON])
        XCTAssertEqual(tokens.count, 1)
        let token = try XCTUnwrap(tokens.first)
        let candidates = try XCTUnwrap(token["candidates"] as? [JSON])
        let choice = try XCTUnwrap(candidates.compactMap { $0["target"] as? JSON }
            .first { $0["session_id"] as? String == target.sessionID })
        var prepare = note
        prepare["selections"] = [["start": try XCTUnwrap(token["start"]),
                                  "end": try XCTUnwrap(token["end"]), "target": choice]]
        let prepared = try command("message_mentions_prepare", prepare, sender)
        note["mention_target"] = try XCTUnwrap(prepared["mention_target"])
        var changed = note
        changed["body"] = body + "!"
        let changedBody = try refusal { try command("message_send", changed, sender) }
        let sent = try command("message_send", note, sender)
        let deliveries = try XCTUnwrap(sent["deliveries"] as? [JSON])
        XCTAssertEqual(deliveries.compactMap { $0["recipient_session_id"] as? String }, [target.sessionID!])
        return [
            "literal_query": try XCTUnwrap(literalTokens.first?["query"]),
            "unprepared": rawRefusal, "ambiguous": try XCTUnwrap(ambiguous["state"]),
            "start": try XCTUnwrap(token["start"]), "end": try XCTUnwrap(token["end"]),
            "candidates": candidates.count, "prepared": try XCTUnwrap(prepared["state"]),
            "changed_body": changedBody, "state": try XCTUnwrap(sent["delivery_status"]),
            "ordinary_routing": try XCTUnwrap(sent["ordinary_routing"]),
            "consumed": try refusal { try command("message_send", note, sender) },
        ]
    }

    struct Setup {
        let task: String
        let free: String
        let triage: String
        let holder: Caller
        let orchestrator: Caller
        let other: Caller

        func copies(_ message: JSON) -> [String] {
            let roles = [holder.sessionID!: "holder", orchestrator.sessionID!: "orchestrator", other.sessionID!: "other"]
            return (message["deliveries"] as? [JSON] ?? []).compactMap {
                ($0["recipient_session_id"] as? String).flatMap { roles[$0] }
            }.sorted()
        }
    }

    func setup() throws -> Setup {
        let holder = try worker("holder"), orchestrator = try worker("orchestrator"), other = try worker("other")
        let ticket = try task("Communication")
        let claimed = try command("work_claim", ["task_id": id(ticket), "expected_revision": ticket["revision"]!], holder)
        XCTAssertEqual(claimed["state"] as? String, "active")
        let started = try command("triage_orchestrate", ["action": "start", "name": "Communication"], orchestrator)
        let triage = (started["triage"] as? JSON) ?? started
        _ = try command("group_membership", ["group_id": id(triage), "task_id": id(ticket),
            "expected_revision": triage["revision"]!, "action": "add"], orchestrator)
        return Setup(task: id(ticket), free: id(try task("Pickup")), triage: id(triage),
                     holder: holder, orchestrator: orchestrator, other: other)
    }

    func observe(_ name: String, in root: URL) throws -> JSON {
        if name == "inbox" { return try inbox() }
        if name == "designation" { return try designation() }
        let setup = try setup()
        switch name {
        case "routing": return try routing(setup)
        case "receipts": return try receipts(setup)
        case "note_inputs": return try noteInputs(setup)
        case "chart_numbers": return try chartNumbers(setup, root.appendingPathComponent("chart-numbers.json"))
        case "receipt_privacy": return try receiptPrivacy(setup)
        case "request": return try request(setup)
        default: throw CoreError("INVALID_INPUT", "Unknown fixture case")
        }
    }

    func chartNumbers(_ setup: Setup, _ input: URL) throws -> JSON {
        let fixture = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: input)) as? JSON)
        let template = try XCTUnwrap(fixture["wire"] as? String)
            .replacingOccurrences(of: "$TICKET", with: setup.task)
        let numbers = try XCTUnwrap(fixture["numbers"] as? [String: String])
        var observations: JSON = [:]
        for (label, token) in numbers {
            let wire = template.replacingOccurrences(of: "$NUMBER", with: token)
            let decoded: Any
            do {
                decoded = try JSONSerialization.jsonObject(with: Data(wire.utf8))
            } catch {
                observations[label] = ["refused": true]
                continue
            }
            let args = try XCTUnwrap(decoded as? JSON)
            let accepted = try XCTUnwrap(args["content"] as? JSON)
            let sender = label == "unsigned_overflow" ? owner : setup.other
            let sent = try command("message_send", args, sender)
            let stored = try router.dbQueue.read { db in
                try router.record(db, id(sent), type: "message")
            }
            let content = try jsonString(XCTUnwrap(stored["content"]))
            let digest = try XCTUnwrap(stored["content_digest"] as? String)
            XCTAssertEqual(content, try jsonString(accepted), label)
            XCTAssertEqual(digest, sent["content_digest"] as? String, label)
            observations[label] = ["content": content, "content_digest": digest]
        }
        return observations
    }

    func edit(_ id: String, type: String, _ update: (inout JSON) throws -> Void) throws {
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) {
                var record = try router.record(db, id, type: type)
                try update(&record)
                try router.save(db, router.revised(record), type: type)
                return .commit
            }
        }
    }

    func routing(_ s: Setup) throws -> JSON {
        let ordinary = try command("message_send", ["task_id": s.task, "body": "Current handlers"], s.other)
        let holder = try command("message_send", ["task_id": s.task, "body": "Holder", "audience": "holder"], s.other)
        let triage = try command("message_send", ["task_id": s.task, "body": "Coordinator", "audience": "orchestrator"], s.other)
        let recipient = ["kind": "session", "session_id": s.other.sessionID!]
        let explicit = try command("message_send", ["task_id": s.task, "body": "One target", "recipient": recipient], s.holder)
        let invalid = try refusal {
            try command("message_send", ["task_id": s.task, "body": "Bad target", "recipient":
                recipient.merging(["generation": "unexpected"]) { _, new in new }], s.other)
        }
        let narrowed = try refusal {
            try command("message_send", ["task_id": s.task, "body": "Protected", "requires_action": true, "audience": "holder"])
        }
        let protected = try command("message_send", ["task_id": s.task, "body": "Owner direction", "requires_action": true])
        XCTAssertEqual(protected["origin"] as? String, "human_ui")
        let pickup = try command("message_send", ["task_id": s.free, "body": "Pending"], s.other)
        try edit(s.triage, type: "group") { group in
            var current = try XCTUnwrap(group["orchestration"] as? JSON)
            current["session_authorization_generation"] = "fixture-stale"
            group["orchestration"] = current
        }
        let stale = try command("message_send", ["task_id": s.task, "body": "Stale orchestration"], s.other)
        let staleNarrow = try refusal {
            try command("message_send", ["task_id": s.task, "body": "Stale selection", "audience": "orchestrator"], s.other)
        }
        let omission = (stale["delivery_omissions"] as? [JSON])?.first
        XCTAssertEqual(s.copies(stale), ["holder"])
        return ["default": s.copies(ordinary), "holder_only": s.copies(holder),
                "orchestrator_only": s.copies(triage), "explicit": s.copies(explicit),
                "exact_shape_refused": invalid == "INVALID_INPUT",
                "stale_omitted": omission?["state"] as? String == "not_delivered_binding_stale"
                    && omission?["recipient_session_id"] as? String == s.orchestrator.sessionID && omission?["id"] == nil,
                "stale_narrow_refused": staleNarrow == "RECIPIENT_CHANGED", "protected_narrow_refused": narrowed == "INVALID_INPUT",
                "protected": s.copies(protected), "pickup_state": pickup["delivery_status"]!, "pickup_copies": s.copies(pickup).count]
    }

    func receipts(_ s: Setup) throws -> JSON {
        let recipient = ["kind": "session", "session_id": s.holder.sessionID!]
        let note = try command("message_send", ["task_id": s.task, "body": "Please reply", "recipient": recipient, "expects_reply": true])
        let delivery = try XCTUnwrap((note["deliveries"] as? [JSON])?.first)
        let deliveryID = id(delivery)
        let wrong = try refusal { try command("message_ack", ["delivery_id": deliveryID], s.orchestrator) }
        func stateAfter(_ pushState: String) throws -> Bool {
            // Replay the transport observation in the disposable reference store.
            // The service inbox and receipt decide whether it was read.
            try edit(deliveryID, type: "delivery") { $0["push_state"] = pushState }
            let inbox = try command("session_inbox", [:], s.holder)
            let rows = try XCTUnwrap(inbox["deliveries"] as? [JSON])
            let row = try XCTUnwrap(rows.first { id($0) == deliveryID })
            return row["state"] as? String == "queued" && row["acknowledged_at"] == nil
        }
        let unknown = try stateAfter("uncertain")
        let accepted = try stateAfter("provider_accepted")
        let forbidden = try refusal {
            try command("message_send", ["task_id": s.task, "body": "Bad reply", "reply_to": id(note),
                "recipient": ["kind": "session", "session_id": s.other.sessionID!]], s.holder)
        }
        _ = try command("message_send", ["task_id": s.task, "body": "Valid reply", "reply_to": id(note)], s.holder)
        let reused = try refusal {
            try command("message_send", ["task_id": s.task, "body": "Duplicate reply", "reply_to": id(note)], s.holder)
        }
        let stale = try command("message_send", ["task_id": s.task, "body": "Generation-bound reply",
            "recipient": recipient, "expects_reply": true])
        try edit(id(stale), type: "message") { $0["reply_recipient_authorization_generation"] = "fixture-stale" }
        let old = try refusal {
            try command("message_send", ["task_id": s.task, "body": "Stale reply", "reply_to": id(stale)], s.holder)
        }
        let ack = try command("message_ack", ["delivery_id": deliveryID], s.holder)
        return ["queued": note["delivery_status"]!, "wrong_recipient_refused": wrong == "FORBIDDEN",
                "unknown_still_queued": unknown, "accepted_still_queued": accepted,
                "owner_reply_explicit_refused": forbidden == "INVALID_INPUT",
                "owner_reply_consumed": reused == "FORBIDDEN", "old_participant_refused": old == "FORBIDDEN",
                "acknowledged": ack["state"]!]
    }

    func noteInputs(_ s: Setup) throws -> JSON {
        let content: JSON = ["schema_version": 1, "blocks": [
            ["block_id": "summary", "type": "markdown", "fallback": "**Review**"]
        ]]
        let rich = try command("message_send", ["task_id": s.task, "body": "**Review**", "content": content], s.other)
        let subject = try command("triage_create", ["name": "Related Triage"])
        let triage = try command("message_send", ["task_id": s.task, "triage_id": id(subject), "body": "Triage context"], s.other)
        let copies = try XCTUnwrap(triage["deliveries"] as? [JSON])
        let orchestrator = copies.first { $0["recipient_session_id"] as? String == s.orchestrator.sessionID }
        let holder = copies.first { $0["recipient_session_id"] as? String == s.holder.sessionID }
        let epicNote = try command("message_send", ["task_id": s.task, "epic_id": epic, "body": "Epic context"])
        let foreign = workspace.deletingLastPathComponent().appendingPathComponent("foreign", isDirectory: true)
        try FileManager.default.createDirectory(at: foreign, withIntermediateDirectories: false)
        let created = try router.handle(method: "project_create", params: [
            "name": "Other group scope", "key_prefix": "CG",
            "root_path": foreign.path, "command_id": uuid()
        ], caller: owner)
        let other = try XCTUnwrap((created["data"] as? JSON)?["id"] as? String)
        let foreignGroup = try command("triage_create", ["name": "Foreign Triage"], in: other)
        let unavailable = try refusal { try command("message_send", [
            "task_id": s.task, "triage_id": id(foreignGroup), "body": "Wrong scope"
        ], s.other) }
        let two = try refusal { try command("message_send", [
            "task_id": s.task, "triage_id": s.triage, "epic_id": epic, "body": "Two groups"
        ], s.other) }
        let mismatch = try refusal { try command("message_send", ["task_id": s.task, "body": "Different", "content": content], s.other) }
        let mixed: JSON = ["schema_version": 1, "blocks": [
            ["block_id": "table", "type": "table", "fallback": "Table / café",
             "columns": [["id": "name", "label": "Name"]], "rows": [["Café"]]],
            ["block_id": "chart", "type": "chart", "fallback": "Chart", "chart_kind": "line",
             "x_label": "X", "y_label": "Y", "series": [["label": "One", "points": [["x": 1e-7, "y": 1e20]]]]],
            ["block_id": "html", "type": "html", "fallback": "HTML",
             "html": "<p class='sample'>Hello &amp; <a href='https://example.com/safe'>link</a></p>",
             "css": "/* safe */ p.sample { color: #123; margin: 1px 0; }"]
        ]]
        let mixedNote = try command("message_send", ["task_id": s.task, "body": "Table / café\n\nChart\n\nHTML", "content": mixed], s.other)
        let invalidHTML: JSON = ["schema_version": 1, "blocks": [
            ["block_id": "html", "type": "html", "fallback": "Unsafe", "html": "<p onclick='x'>Text</p>", "css": ""]
        ]]
        let invalid = try refusal { try command("message_send", ["task_id": s.task, "body": "Unsafe", "content": invalidHTML], s.other) }
        let source = workspace.appendingPathComponent("synthetic-attachment.txt")
        try Data("Synthetic media fixture".utf8).write(to: source)
        let attachment = try command("attachment_add", ["task_id": s.task, "path": source.path])
        let media: JSON = ["schema_version": 1, "blocks": [
            ["block_id": "media", "type": "media", "fallback": "Media", "media_kind": "text",
             "attachment_ref": ["attachment_id": id(attachment), "sha256": try XCTUnwrap(attachment["sha256"]),
                                "representation": "original"]]
        ]]
        let mediaNote = try command("message_send", ["task_id": s.task, "body": "Media", "content": media], s.other)
        let mediaRefusal = try refusal { try command("message_send", ["task_id": s.free, "body": "Media", "content": media], s.other) }
        return ["content_preserved": try jsonString(XCTUnwrap(rich["content"])) == jsonString(content),
            "content_schema_version": try XCTUnwrap(rich["content_schema_version"]),
            "content_digest": try XCTUnwrap(rich["content_digest"]),
            "triage_keeps_ticket": triage["task_id"] as? String == s.task && triage["triage_id"] as? String == id(subject),
            "epic_keeps_ticket": epicNote["task_id"] as? String == s.task && epicNote["epic_id"] as? String == epic,
            "ticket_route": s.copies(triage), "foreign_group_refused": unavailable == "NOT_FOUND",
            "two_groups_refused": two == "INVALID_INPUT", "fallback_mismatch": mismatch,
            "routing_labels": orchestrator?["triage_id"] as? String == s.triage
                && (orchestrator?["label"] as? String)?.contains("which holds") == true
                && (holder?["label"] as? String)?.contains("which orchestrates Communication") == true,
            "mixed_content_digest": try XCTUnwrap(mixedNote["content_digest"]),
            "invalid_html": invalid, "valid_media": try jsonString(XCTUnwrap(mediaNote["content"])) == jsonString(media),
            "cross_ticket_media": mediaRefusal]
    }

    func receiptPrivacy(_ s: Setup) throws -> JSON {
        let note = try command("message_send", ["task_id": s.task, "body": "Receipt projection",
            "recipient": ["kind": "session", "session_id": s.holder.sessionID!]])
        let delivery = try XCTUnwrap((note["deliveries"] as? [JSON])?.first)
        try edit(id(delivery), type: "delivery") {
            $0["transport_receipt"] = ["route": "codex_app_queue", "result": "provider_accepted", "source": "vscode",
                "queued_item_id": "synthetic-queue-item", "open_exit_status": 0, "reason_code": "synthetic-private-marker",
                "provider_path": "synthetic-private-marker"]
            $0["future_adapter_private_field"] = "synthetic-private-marker"
        }
        let listed = try command("message_delivery_list", ["task_id": s.task, "message_id": id(note)], s.holder)
        let receipt = try XCTUnwrap((listed["deliveries"] as? [JSON])?.first)
        return ["private_absent": try !jsonString(receipt).contains("synthetic-private-marker") && receipt["transport_receipt"] == nil,
            "recipient_exact": receipt["recipient_session_id"] as? String == s.holder.sessionID,
            "state": try XCTUnwrap(receipt["state"]), "route_receipt": try XCTUnwrap(receipt["route_receipt"])]
    }

    func inbox() throws -> JSON {
        let holder = try worker("inbox")
        let second = try worker("inbox-second")
        let sid = try XCTUnwrap(holder.sessionID)
        let alternate = workspace.deletingLastPathComponent().appendingPathComponent("other", isDirectory: true)
        try FileManager.default.createDirectory(at: alternate, withIntermediateDirectories: false)
        let created = try router.handle(method: "project_create", params: [
            "name": "Additional inbox project", "key_prefix": "CI",
            "root_path": alternate.path, "command_id": uuid()
        ], caller: owner)
        let other = try XCTUnwrap((created["data"] as? JSON)?["id"] as? String)
        let ordered = [project, other].sorted(by: >)
        let scoped = Caller(role: "worker", installation: holder.installation, projectIDs: ordered,
                            sessionID: sid, workspace: workspace.path, executionDomain: holder.executionDomain)
        try edit(sid, type: "session") { $0["project_ids"] = ordered }
        let generation = try router.dbQueue.read { db in
            try router.sessionGeneration(router.record(db, sid, type: "session"))
        }
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) {
                for pid in ordered.reversed() {
                    for item in 1...132 {
                        let mid = uuid(), did = uuid()
                        try router.save(db, ["id": mid, "revision": 1, "project_id": pid, "body": "Fixture",
                            "kind": "note", "origin": "system", "author": "system", "author_session_id": "system",
                            "created_at": 1000000 - item], type: "message")
                        try router.save(db, ["id": did, "revision": 1, "project_id": pid, "message_id": mid,
                            "recipient_session_id": sid, "recipient_authorization_generation": item == 132 ? "stale" : generation,
                            "state": "queued", "created_at": 1000000, "fixture_ordinal": item], type: "delivery")
                        if item == 131 {
                            try db.execute(sql: "UPDATE records SET data=json_remove(data,'$.id') WHERE id=?", arguments: [did])
                        }
                    }
                }
                // Make a canonical row unreadable before its recipient can be determined.
                let did = uuid()
                try router.save(db, ["id": did, "revision": 1, "project_id": project, "message_id": uuid(),
                    "recipient_session_id": sid, "recipient_authorization_generation": generation,
                    "state": "queued", "created_at": 1000000], type: "delivery")
                try db.execute(sql: "UPDATE records SET data=json_remove(data,'$.id','$.recipient_session_id') WHERE id=?", arguments: [did])
                return .commit
            }
        }
        func read(_ fields: JSON, as caller: Caller) throws -> JSON {
            let reply = try router.handle(method: "session_inbox", params: fields, caller: caller)
            if let error = reply["error"] as? JSON {
                throw CoreError(error["code"] as? String ?? "UNKNOWN", error["message"] as? String ?? "")
            }
            return try XCTUnwrap(reply["data"] as? JSON)
        }
        let selected = try read(["project_id": project], as: scoped)
        let alternateScope = Caller(role: "worker", installation: holder.installation, projectIDs: ordered,
                                    sessionID: sid, workspace: alternate.path, executionDomain: holder.executionDomain)
        let unrelated = try read(["project_id": other], as: alternateScope)
        let secondInbox = try command("session_inbox", [:], second)
        XCTAssertEqual((secondInbox["deliveries"] as? [JSON])?.count, 0)
        let all = try router.dbQueue.read { db in try router.inbox(db, [:], scoped) }
        let page = try XCTUnwrap(selected["deliveries"] as? [JSON])
        let deliveries = try XCTUnwrap(all["deliveries"] as? [JSON])
        let order = [deliveries.first, deliveries.last].map { $0?["project_id"] as? String == ordered[0] ? "first" : "second" }
        return ["selected_count": page.count, "selected_first": try XCTUnwrap(page.first?["fixture_ordinal"]),
                "selected_last": try XCTUnwrap(page.last?["fixture_ordinal"]), "selected_malformed": selected["skipped_malformed"]!,
                "all_count": deliveries.count, "project_order": order, "all_malformed": all["skipped_malformed"]!,
                "native_recovery_empty": (all["native_recovery"] as? [JSON])?.isEmpty == true,
                "second_recipient_malformed": try XCTUnwrap(secondInbox["skipped_malformed"]),
                "unrelated_project_malformed": try XCTUnwrap(unrelated["skipped_malformed"])]
    }

    func designation() throws -> JSON {
        let worker = try worker("designation")
        let session = try XCTUnwrap(worker.sessionID)
        let homeTicket = id(try task("Home"))
        let grantAnswer = [["question_id": "access", "text": "This session can use all projects"]]
        func requestAndAnswer(_ ticket: String, _ pid: String, _ title: String) throws -> JSON {
            let request = try command("human_request_create", ["task_id": ticket, "title": title,
                "questions": [["id": "access", "prompt": title]]], worker, in: pid)
            let record = try command("human_request_answer", ["request_id": id(request),
                "expected_revision": request["revision"]!, "answers": grantAnswer], in: pid)
            let response = try XCTUnwrap((record["responses"] as? [JSON])?.last)
            return ["request_id": id(request), "response_id": id(response)]
        }
        func ownerSet(_ fields: JSON) throws -> JSON {
            var args = fields
            args["command_id"] = uuid()
            let wire = try router.handle(method: "checklist_orchestrator_set", params: args, caller: owner)
            if let error = wire["error"] as? JSON {
                throw CoreError(error["code"] as? String ?? "UNKNOWN", error["message"] as? String ?? "")
            }
            return try XCTUnwrap(wire["data"] as? JSON)
        }
        let first = try requestAndAnswer(homeTicket, project, "Who may use all projects?")
        let applied = try command("orchestrator_designation_apply_answer", first, worker)
        XCTAssertEqual(applied["status"] as? String, "designated_from_answer")
        let revoke = try ownerSet(["action": "revoke", "expected_revision": 1])
        XCTAssertTrue(revoke["designation"] is NSNull)
        let revoked = try refusal { try command("orchestrator_designation_apply_answer", first, worker) }
        _ = try ownerSet(["action": "designate", "expected_revision": 2, "session_id": session])

        let root = workspace.deletingLastPathComponent().appendingPathComponent("other", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        let wire = try router.handle(method: "project_create", params: ["name": "Answer project",
            "key_prefix": "CG", "root_path": root.path, "command_id": uuid()], caller: owner)
        let foreign = id(try XCTUnwrap(wire["data"] as? JSON))
        let group = try command("epic_create", ["name": "Foreign"], in: foreign)
        let ticket = try command("task_create", ["title": "Foreign request", "brief": "Synthetic", "epic_id": id(group)],
                                 in: foreign)
        let answer = try requestAndAnswer(id(ticket), foreign, "Confirm the installation grant")
        let result = try command("orchestrator_designation_apply_answer", answer, worker, in: foreign)
        let current = try router.handle(method: "checklist_orchestrator_get", params: [:], caller: owner)
        let data = try XCTUnwrap(current["data"] as? JSON)
        let designation = try XCTUnwrap(data["designation"] as? JSON)
        return ["applied": try XCTUnwrap(result["status"]),
                "home_separate": designation["project_id"] as? String == project && project != foreign,
                "revoked_answer_refused": revoked == "ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED"]
    }

    func request(_ s: Setup) throws -> JSON {
        let title = "Owner response", prompt = "What should happen?"
        let questions = [["id": "owner-choice", "prompt": prompt],
                         ["id": "evidence", "type": "check", "prompt": "Was the Demo checked?"]]
        let request = try command("human_request_create", ["task_id": s.task, "title": title, "questions": questions], s.other)
        let partialFields: JSON = ["request_id": id(request), "expected_revision": request["revision"]!, "response": "answered",
            "explanation": "Inspection still pending", "answers": [
                ["question_id": "owner-choice", "text": "Continue"], ["question_id": "evidence", "result": "not_checked"]]]
        let forged = try refusal { try command("human_request_answer", partialFields, s.other) }
        let partial = try command("human_request_answer", partialFields)
        let complete = try command("human_request_answer", ["request_id": id(request),
            "expected_revision": partial["revision"]!, "response": "answered", "answers": [
                ["question_id": "owner-choice", "text": "Continue"], ["question_id": "evidence", "result": "passed"]]])
        var repeatFields: JSON = ["task_id": s.task, "title": "Another request", "questions": [["id": "owner-choice", "prompt": prompt]]]
        let repeated = try refusal { try command("human_request_create", repeatFields, s.other) }
        let partialResponse = try XCTUnwrap((partial["responses"] as? [JSON])?.first)
        let finalResponse = try XCTUnwrap((complete["responses"] as? [JSON])?.last)
        repeatFields["supersedes_answer_id"] = id(finalResponse)
        repeatFields["supersede_reason"] = "New circumstances"
        let superseded = try command("human_request_create", repeatFields, s.other)
        return ["state_after_partial": partial["state"]!, "partial_complete": partialResponse["complete"]!,
                "partial_origin": partialResponse["origin"]!, "partial_recipients": s.copies(try XCTUnwrap(partial["message"] as? JSON)),
                "final_state": complete["state"]!, "final_complete": finalResponse["complete"]!,
                "worker_answer_refused": ["FORBIDDEN", "HUMAN_CHANNEL_REQUIRED"].contains(forged),
                "covered_refused": repeated == "COVERED_BY_EARLIER_ANSWER", "superseded_allowed": superseded["state"] as? String == "pending"]
    }
}
