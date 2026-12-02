import Foundation
import XCTest
@testable import ChecklistCore

/// Synthetic domain parity only; no native check or live review is recorded.
final class ReviewCases: XCTestCase {
    func test3D() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3D_RUN"] else {
            throw XCTSkip("Run through the package 3D differential gate")
        }
        let run = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let expected = try XCTUnwrap(JSONSerialization.jsonObject(
            with: Data(contentsOf: run.appendingPathComponent("scenarios.json"))) as? JSON)
        let selected = ProcessInfo.processInfo.environment["CHECKLIST_3D_CASE"]
        var results: JSON = [:]
        for name in expected.keys.sorted() where selected == nil || selected == name {
            let root = run.appendingPathComponent(name, isDirectory: true)
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
            let fixture = try ReviewReference(root)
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

private final class ReviewReference {
    let router: CommandRouter
    let workspace: URL
    let owner = Caller(role: "owner", installation: "fixture-owner", projectIDs: [])
    let project: String
    let epic: String

    init(_ root: URL) throws {
        workspace = root.appendingPathComponent("workspace", isDirectory: true)
        try FileManager.default.createDirectory(at: workspace, withIntermediateDirectories: false)
        router = try CommandRouter(root: root.appendingPathComponent("store", isDirectory: true))
        let created = try router.handle(method: "project_create", params: [
            "name": "Review fixture", "key_prefix": "RF", "root_path": workspace.path, "command_id": uuid()
        ], caller: owner)
        project = try XCTUnwrap((created["data"] as? JSON)?["id"] as? String)
        let createdEpic = try router.handle(method: "epic_create", params: [
            "project_id": project, "name": "Review cases", "command_id": uuid()
        ], caller: owner)
        epic = try XCTUnwrap((createdEpic["data"] as? JSON)?["id"] as? String)
    }

    private func command(_ method: String, _ arguments: JSON = [:], _ caller: Caller? = nil,
                         commandID: String? = nil) throws -> JSON {
        var input = arguments
        input["project_id"] = project
        if !CommandRouter.readMethods.contains(method) { input["command_id"] = commandID ?? uuid() }
        let wire = try router.handle(method: method, params: input, caller: caller ?? owner)
        if let error = wire["error"] as? JSON {
            throw CoreError(error["code"] as? String ?? "UNKNOWN", error["message"] as? String ?? "")
        }
        return try XCTUnwrap(wire["data"] as? JSON)
    }

    private func failure(_ body: () throws -> JSON) throws -> String {
        do { _ = try body() } catch let error as CoreError { return error.code }
        XCTFail("Expected refusal")
        return "UNEXPECTED_SUCCESS"
    }

    private func id(_ value: JSON) -> String { value["id"] as! String }

    /// All observations use the public read projection, not database mutations.
    private func record(_ collection: String, _ identity: String) throws -> JSON {
        let snapshot = try command("snapshot")
        return try XCTUnwrap((snapshot[collection] as? [JSON])?.first { $0["id"] as? String == identity })
    }

    private func task(_ value: JSON) throws -> JSON { try command("task_get", ["task_id": id(value)]) }
    private func status(_ value: JSON) throws -> String { try XCTUnwrap(task(value)["status_category"] as? String) }

    private func agent(_ name: String, domain: String? = nil) throws -> Caller {
        let session = uuid(), installation = "fixture-\(name)", execution = domain ?? "codex:fixture-\(name)"
        _ = try command("session_register", ["session_id": session, "installation": installation,
            "provider": "codex", "role": "worker", "workspace": workspace.path, "execution_domain": execution])
        return Caller(role: "worker", installation: installation, projectIDs: [project],
            sessionID: session, workspace: workspace.path, executionDomain: execution)
    }

    private func ready(_ title: String) throws -> JSON {
        let created = try command("task_create", ["title": title, "brief": "Synthetic decision requirement",
            "epic_id": epic, "kind": "question"])
        return try command("task_edit", ["task_id": id(created), "expected_revision": created["revision"]!,
            "patch": ["readiness": "ready"]])
    }

    private func auth(_ attempt: JSON, _ extra: JSON = [:]) -> JSON {
        ["attempt_id": id(attempt), "claim_token": attempt["claim_token"]!].merging(extra) { _, new in new }
    }

    private func claim(_ value: JSON, _ caller: Caller, extra: JSON = [:]) throws -> JSON {
        let current = try task(value)
        return try command("work_claim", ["task_id": id(value), "expected_revision": current["revision"]!]
            .merging(extra) { _, new in new }, caller)
    }

    private func submit(_ attempt: JSON, _ caller: Caller, evidence: JSON? = nil) throws -> JSON {
        try command("work_submit", auth(attempt, ["acceptance_revision": 1,
            "evidence_manifest": evidence ?? ["kind": "decision", "decision": ["text": "Synthetic exact decision"]]]), caller)
    }

    private func submitted(_ title: String, _ author: Caller) throws -> JSON {
        try submit(claim(ready(title), author), author)
    }

    private func selectors(_ submitted: JSON, gate: String = "review") throws -> JSON {
        let value = try XCTUnwrap(submitted["task"] as? JSON), current = try task(value)
        let request = try XCTUnwrap((try command("snapshot")["review_requests"] as? [JSON])?.first {
            $0["task_id"] as? String == id(value) && $0["manifest_id"] as? String == submitted["manifest_id"] as? String
                && $0["gate"] as? String == gate && $0["state"] as? String == "queued"
        })
        return ["task_id": id(value), "expected_revision": current["revision"]!, "phase": "review",
            "review_request_id": id(request), "target_manifest_id": submitted["manifest_id"]!, "gate": gate]
    }

    private func review(_ submitted: JSON, _ reviewer: Caller) throws -> JSON {
        try command("work_claim", selectors(submitted), reviewer)
    }

    private func verdict(_ attempt: JSON, _ kind: String, extra: JSON = [:]) -> JSON {
        auth(attempt, ["review_request_id": attempt["review_request_id"]!, "target_manifest_id": attempt["manifest_id"]!,
            "gate": attempt["gate"]!, "verdict": kind, "checks": []]).merging(extra) { _, new in new }
    }

    private func assessment(_ attempt: JSON, _ reviewer: Caller) throws -> JSON {
        let context = try command("review_context", ["task_id": attempt["task_id"]!,
            "review_request_id": attempt["review_request_id"]!, "target_manifest_id": attempt["manifest_id"]!,
            "gate": attempt["gate"]!], reviewer)
        let contract = try XCTUnwrap(context["review_contract"] as? JSON)
        let artifact = try command("review_evidence_add", auth(attempt, ["title": "Synthetic assessment",
            "body": "Synthetic domain fixture inspected this exact immutable decision."]), reviewer)
        let ref: JSON = ["artifact_id": id(artifact), "sha256": artifact["sha256"]!]
        func rows(_ key: String) -> [JSON] {
            (contract[key] as? [JSON] ?? []).map { ["requirement_id": $0["id"]!, "result": "pass",
                "rationale": "Synthetic fixture requirement observed.", "evidence_refs": [ref]] }
        }
        let instructions = contract["project_instruction_refs"] as? [JSON] ?? []
        return ["contract_sha256": contract["sha256"]!, "target_manifest_id": attempt["manifest_id"]!,
            "acceptance": rows("acceptance"), "project_requirements": rows("project_requirements"),
            "evidence_refs": [ref], "instruction_coverage": instructions,
            "all_applicable_project_requirements_assessed": true, "additional_requirements": []]
    }

    private func passing(_ attempt: JSON, _ reviewer: Caller, extra: JSON = [:]) throws -> JSON {
        verdict(attempt, "pass", extra: ["review_assessment": try assessment(attempt, reviewer)]
            .merging(extra) { _, new in new })
    }

    private func ended(_ attempt: JSON, _ caller: Caller) throws -> String {
        try failure { try command("work_checkpoint", auth(attempt, ["progress": "After verdict"]), caller) }
    }

    func observe(_ name: String) throws -> JSON {
        switch name {
        case "submission": return try submission()
        case "independence": return try independence()
        case "verdicts": return try verdicts()
        case "return_triage": return try returnTriage()
        case "gates": return try gates()
        case "reentry": return try reentry()
        case "batches": return try batches()
        default: throw CoreError("INVALID_FIXTURE", name)
        }
    }

    private func submission() throws -> JSON {
        let author = try agent("submit-author"), reviewer = try agent("submit-reviewer"), value = try ready("Submission")
        let attempt = try claim(value, author)
        let missing = try failure { try command("work_submit", auth(attempt, ["acceptance_revision": 1]), author) }
        let result = try submit(attempt, author), alternate = try submitted("Foreign target", author)
        let manifest = try record("manifests", result["manifest_id"] as! String)
        let decision = (manifest["evidence"] as! JSON)["decision"] as! JSON
        var wrong = try selectors(result)
        wrong["review_request_id"] = (alternate["review_request_ids"] as! [String])[0]
        wrong["target_manifest_id"] = alternate["manifest_id"]
        let wrongTarget = try failure { try command("work_claim", wrong, reviewer) }
        let request = try record("review_requests", (result["review_request_ids"] as! [String])[0])
        return try ["missing_evidence": missing, "status": status(value), "implementation_state": record("attempts", id(attempt))["state"]!,
            "old_authority": ended(attempt, author), "target_matches_ticket": manifest["task_id"] as? String == id(value),
            "evidence_kind": (manifest["evidence"] as! JSON)["kind"]!, "request_state": request["state"]!,
            "decision_text": decision["text"]!, "decision_digest_valid": decision["sha256"] as? String == hash(Data("Synthetic exact decision".utf8)),
            "request_target_matches": request["manifest_id"] as? String == result["manifest_id"] as? String,
            "wrong_ticket_target": wrongTarget]
    }

    private func independence() throws -> JSON {
        let parent = try agent("prior-holder", domain: "codex:shared-fixture"), child = try agent("accepted-child", domain: "codex:shared-fixture")
        let successor = try agent("current-holder"), reviewer = try agent("independent")
        try FileManager.default.createDirectory(at: workspace.appendingPathComponent("src"), withIntermediateDirectories: false)
        let value = try ready("Contributor history")
        let original = try claim(value, parent, extra: ["file_scopes": [["path": "src", "access": "write"]]])
        let offer = try command("work_delegate", auth(original, ["child_session_id": child.sessionID!,
            "file_scopes": [["path": "src/child.txt", "access": "write"]], "lane_scopes": []]), parent)
        let accepted = try command("work_child_accept", ["delegation_id": id(offer)], child)
        _ = try command("work_release", auth(accepted, ["reason": "Synthetic delegated implementation complete"]), child)
        let taken = try command("work_takeover", ["task_id": id(value), "expected_revision": try task(value)["revision"]!,
            "reason": "Synthetic prior holder takeover"], successor)
        let result = try submit(taken, successor), input = try selectors(result)
        let prior = try failure { try command("work_claim", input, parent) }
        let delegated = try failure { try command("work_claim", input, child) }
        let current = try failure { try command("work_claim", input, successor) }
        _ = try command("work_claim", input, reviewer)
        return try ["prior_holder": prior, "accepted_child": delegated, "current_holder": current, "independent_status": status(value)]
    }

    private func verdicts() throws -> JSON {
        let author = try agent("verdict-author"), reviewer = try agent("verdict-reviewer"), other = try agent("pickup-reviewer")
        var output: JSON = [:]
        for kind in ["pass", "reject", "evidence_missing", "not_run", "implementation_blocked", "reviewer_blocked", "unavailable_holder"] {
            let implementing = kind == "unavailable_holder" ? try agent("unavailable") : author
            let submitted = try submitted(kind, implementing), value = submitted["task"] as! JSON
            let attempt = try review(submitted, reviewer)
            let input = try verdictInput(kind, attempt, reviewer)
            if kind == "unavailable_holder" {
                let session = try record("sessions", implementing.sessionID!)
                _ = try command("session_update", ["session_id": implementing.sessionID!, "expected_revision": session["revision"]!, "state": "ended"])
            }
            let commandID = uuid(), result = try command("review_record", input, reviewer, commandID: commandID)
            let replay = try command("review_record", input, reviewer, commandID: commandID)
            XCTAssertEqual(try jsonString(result), try jsonString(replay))
            let current = try task(value), request = try record("review_requests", attempt["review_request_id"] as! String)
            let route = result["implementation_return"] as? JSON
            var row: JSON = ["status": current["status_category"]!, "request_state": request["state"]!,
                "attempt_state": try record("attempts", id(attempt))["state"]!, "old_authority": try ended(attempt, reviewer),
                "has_target": current["current_manifest_id"] != nil, "has_active_attempt": current["active_attempt_id"] != nil,
                "completed": (result["completion"] as? JSON)?["completed"] ?? false, "replay_equal": true,
                "return_state": route?["state"] ?? NSNull(), "returned_to_implementer": route?["session_id"] as? String == implementing.sessionID,
                "no_disclosed_token": result["claim_token"] == nil]
            if kind == "reviewer_blocked" { _ = try review(submitted, other); row["another_reviewer_can_claim"] = true }
            if kind == "unavailable_holder" { _ = try claim(value, other); row["another_implementer_can_claim"] = true }
            output[kind] = row
        }
        return output
    }

    private func verdictInput(_ kind: String, _ attempt: JSON, _ reviewer: Caller) throws -> JSON {
        switch kind {
        case "pass": return try passing(attempt, reviewer)
        case "evidence_missing", "unavailable_holder":
            return verdict(attempt, "evidence_missing", extra: ["reason": "Missing synthetic evidence"])
        case "not_run":
            return verdict(attempt, "not_run", extra: ["reason": "Synthetic check unavailable", "check": "synthetic check"])
        case "implementation_blocked":
            return verdict(attempt, "blocked", extra: ["blocked_on": "implementation", "reason": "Implementation input required"])
        case "reviewer_blocked":
            return verdict(attempt, "blocked", extra: ["blocked_on": "reviewer", "reason": "Reviewer input required"])
        case "reject": return verdict(attempt, "reject")
        default: throw CoreError("INVALID_FIXTURE", kind)
        }
    }

    private func returnTriage() throws -> JSON {
        let holder = try agent("return-holder"), reviewer = try agent("return-reviewer")
        let orchestrator = try agent("return-orchestrator")
        let implementing = try command("triage_orchestrate", ["action": "start", "name": "Implementation Triage"], orchestrator)
        let reviewing = try command("triage_orchestrate", ["action": "start", "name": "Review Triage"], reviewer)
        let roles = [holder.sessionID!: "holder", reviewer.sessionID!: "reviewer", orchestrator.sessionID!: "orchestrator"]
        var output: JSON = [:]
        for name in ["reject", "evidence_missing", "not_run", "implementation_blocked", "reviewer_blocked", "pass", "finished"] {
            let value = try ready(name)
            try membership(implementing, value, "add", orchestrator)
            let submitted = try submit(claim(value, holder), holder)
            let attempt = try review(submitted, reviewer)
            XCTAssertTrue(try contains(reviewing, value))
            if name == "finished" {
                _ = try command("triage_orchestrate", ["action": "finish", "triage_id": id(implementing),
                    "expected_revision": group(implementing)["revision"]!], orchestrator)
            }
            let input = try verdictInput(name == "finished" ? "evidence_missing" : name, attempt, reviewer)
            let commandID = uuid()
            let result = try command("review_record", input, reviewer, commandID: commandID)
            let replay = try command("review_record", input, reviewer, commandID: commandID)
            let saved = try record("reviews", id(result))
            let noticeID = returnNoticeID(result)
            let history = try command("history_list", ["task_id": id(value)])
            let messages = try XCTUnwrap(history["messages"] as? [JSON])
            var recipients: [String] = []
            if let noticeID {
                let receipts = try command("message_delivery_list", ["task_id": id(value), "message_id": noticeID], reviewer)
                recipients = try XCTUnwrap(receipts["deliveries"] as? [JSON]).map { delivery in
                    XCTAssertEqual(delivery["state"] as? String, "queued")
                    let session = try XCTUnwrap(delivery["recipient_session_id"] as? String)
                    return roles[session] ?? "other"
                }.sorted()
            }
            let membership = try contains(implementing, value) ? "implementation" : (contains(reviewing, value) ? "review" : "none")
            output[name] = ["status": try status(value), "membership": membership,
                "notice": ["count": messages.count, "recipients": recipients,
                    "saved_id_matches": noticeID != nil && noticeID == returnNoticeID(saved) && messages.contains { id($0) == noticeID }],
                "replay_equal": try jsonString(result) == jsonString(replay)]
        }
        return output
    }

    private func returnNoticeID(_ verdict: JSON) -> String? {
        verdict["return_notice_message_id"] as? String ?? (verdict["implementation_return"] as? JSON)?["message_id"] as? String
    }

    private func contains(_ group: JSON, _ value: JSON) throws -> Bool {
        (try self.group(group)["task_ids"] as? [String])?.contains(id(value)) ?? false
    }

    private func gates() throws -> JSON {
        let current = try record("projects", project)
        _ = try command("policy_apply", ["expected_revision": current["revision"]!, "policy": ["required_gates": ["review", "human_approval"]]])
        let author = try agent("gate-author"), reviewer = try agent("gate-reviewer"), value = try ready("Two required gates")
        let attempt = try claim(value, author), file = workspace.appendingPathComponent("candidate.txt")
        try Data("Synthetic immutable candidate".utf8).write(to: file)
        let artifact = try command("attachment_add", ["task_id": id(value), "path": file.path], author)
        let submitted = try submit(attempt, author, evidence: ["kind": "artifact", "artifact_refs": [["artifact_id": id(artifact), "sha256": artifact["sha256"]!]]])
        let review = try review(submitted, reviewer)
        let first = try command("review_record", passing(review, reviewer), reviewer)
        let afterFirst = try status(value), humanSelector = try selectors(submitted, gate: "human_approval")
        let request = try command("human_request_create", ["task_id": id(value), "title": "Synthetic exact approval",
            "target_attachment_id": id(artifact), "review_request_id": humanSelector["review_request_id"]!,
            "target_manifest_id": submitted["manifest_id"]!, "questions": [["id": "approve", "type": "approval", "prompt": "Inspect the synthetic exact candidate"]]])
        let context = try command("task_context", ["task_id": id(value)])
        _ = try command("human_request_answer", ["request_id": id(request), "expected_revision": request["revision"]!,
            "target_sha256": artifact["sha256"]!, "answers": [["question_id": "approve", "result": "approved"]],
            "direction_cursor": context["direction_cursor"]!, "expected_task_revision": (context["task"] as! JSON)["revision"]!])
        return try ["first_status": afterFirst, "first_completed": (first["completion"] as! JSON)["completed"]!,
            "first_waiting_for": (first["completion"] as! JSON)["waiting_for"]!, "first_claim_ended": ended(review, reviewer),
            "last_status": status(value), "required_gates": ["review", "human_approval"]]
    }

    private func reentry() throws -> JSON {
        let author = try agent("reentry-author"), firstReviewer = try agent("first-reviewer"), secondReviewer = try agent("second-reviewer")
        let first = try submitted("Reentry and finding", author), value = first["task"] as! JSON, old = try review(first, firstReviewer)
        let rejected = try command("review_record", verdict(old, "reject", extra: ["findings": [["client_ref": "defect",
            "description": "Synthetic decision needs correction", "severity": "blocking", "evidence_refs": []]]]), firstReviewer)
        let finding = try XCTUnwrap((rejected["findings"] as? [JSON])?.first)
        let next = try submit(claim(value, author), author), unclaimed = try task(value)["active_attempt_id"] == nil
        let replacement = try review(next, secondReviewer)
        let unresolved = try failure { try command("review_record", passing(replacement, secondReviewer), secondReviewer) }
        let nextManifest = try record("manifests", next["manifest_id"] as! String)
        let decision = (nextManifest["evidence"] as! JSON)["decision"] as! JSON
        let input = try passing(replacement, secondReviewer, extra: ["finding_resolutions": [["finding_id": id(finding),
            "disposition": "resolved", "reason": "Synthetic corrected target inspected", "evidence_refs": [["decision_sha256": decision["sha256"]!]]]],
            "findings": [["client_ref": "advice", "description": "Synthetic optional improvement", "severity": "advice", "evidence_refs": []]]])
        _ = try command("review_record", input, secondReviewer)
        let disposition = try record("findings", id(finding))
        return try ["fresh_target": first["manifest_id"] as? String != next["manifest_id"] as? String,
            "fresh_request": (first["review_request_ids"] as! [String])[0] != (next["review_request_ids"] as! [String])[0],
            "no_previous_reviewer_claim": unclaimed, "old_reviewer_authority": ended(old, firstReviewer),
            "replacement_is_different": replacement["session_id"] as? String == secondReviewer.sessionID,
            "unresolved_refusal": unresolved, "finding_state": disposition["state"]!, "status": status(value)]
    }

    private func group(_ value: JSON) throws -> JSON {
        try XCTUnwrap((command("triage_list", ["triage_id": id(value)])["groups"] as? [JSON])?.first)
    }

    private func membership(_ group: JSON, _ value: JSON, _ action: String, _ caller: Caller? = nil) throws {
        _ = try command("group_membership", ["group_id": id(group), "expected_revision": try self.group(group)["revision"]!,
            "task_id": id(value), "action": action], caller)
    }

    private func batches() throws -> JSON {
        let author = try agent("batch-author"), reviewer = try agent("batch-reviewer")
        let first = try submitted("Passing sibling", author), second = try submitted("Failing sibling", author)
        let added = try submitted("Later live member", author)
        let triage = try command("triage_create", ["name": "Frozen review cohort", "purpose": "Synthetic frozen batch"])
        let a = first["task"] as! JSON, b = second["task"] as! JSON, c = added["task"] as! JSON
        try membership(triage, a, "add"); try membership(triage, b, "add")
        let read = try command("review_batch_inputs", ["triage_id": id(triage)], reviewer)
        let batch = try command("batch_prepare", ["triage_id": id(triage), "expected_revision": read["triage_revision"]!,
            "phase": "review", "tasks": read["tasks"]!], reviewer)
        let frozen = try jsonString(batch["members"]!)
        try membership(triage, b, "remove"); try membership(triage, c, "add")
        let dispatched = try command("batch_claim", ["batch_id": id(batch), "expected_revision": batch["revision"]!,
            "policy_revision": batch["policy_revision"]!], reviewer)
        let claims = try XCTUnwrap(dispatched["claims"] as? [JSON])
        let pass = try XCTUnwrap(claims.first { $0["task_id"] as? String == id(a) })
        let reject = try XCTUnwrap(claims.first { $0["task_id"] as? String == id(b) })
        let passing = try passing(pass, reviewer), rejected = verdict(reject, "reject")
        let incomplete = try failure { try command("batch_review_record", ["batch_id": id(batch), "expected_revision": batch["revision"]!,
            "members": [passing]], reviewer) }
        let unchanged = try status(a) == "review" && status(b) == "review"
        var invalid = rejected; invalid["verdict"] = "invalid"
        let invalidMember = try failure { try command("batch_review_record", ["batch_id": id(batch), "expected_revision": batch["revision"]!,
            "members": [passing, invalid]], reviewer) }
        let rolledBack = try status(a) == "review" && record("attempts", id(pass))["state"] as? String == "active"
        _ = try command("batch_review_record", ["batch_id": id(batch), "expected_revision": batch["revision"]!,
            "members": [passing, rejected]], reviewer)
        let current = try command("batch_get", ["batch_id": id(batch)])
        let outcomes = current["outcomes"] as? [JSON] ?? []
        let accepted = outcomes.first { $0["task_id"] as? String == id(a) }
        let failed = outcomes.first { $0["task_id"] as? String == id(b) }
        return try ["frozen_members_unchanged": frozen == jsonString(current["members"]!),
            "claims_match_frozen": Set(claims.compactMap { $0["task_id"] as? String }) == Set([id(a), id(b)]),
            "late_member_unclaimed": task(c)["active_attempt_id"] == nil, "incomplete_set": incomplete,
            "incomplete_unchanged": unchanged, "invalid_member": invalidMember, "invalid_member_rollback": rolledBack,
            "passing_status": status(a), "failed_status": status(b), "late_status": status(c),
            "passing_accepted": accepted?["accepted"] ?? false, "passing_completed": accepted?["completed"] ?? false,
            "failed_outcome": failed?["state"] ?? NSNull(), "passing_old_authority": ended(pass, reviewer),
            "failed_old_authority": ended(reject, reviewer)]
    }
}
