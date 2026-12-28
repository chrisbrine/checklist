@testable import ChecklistNeedsYou
@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

final class NeedsYouRequestTests: XCTestCase, @unchecked Sendable {
    func testSingleAndMultiSelectCustomAnswerTransitionsAndSubmission() async throws {
        let single = try RequestQuestion(wire([
            "id": "route", "type": "choice", "prompt": "Choose rollout route", "required": true,
            "multiple": false, "allow_custom": true,
            "options": [["id": "auto", "label": "Automatic"], ["id": "manual", "label": "Manual"]],
        ]))
        let multi = try RequestQuestion(wire([
            "id": "checks", "type": "choice", "prompt": "Select checks", "required": false,
            "multiple": true, "allow_custom": true,
            "options": [["id": "a", "label": "Alpha"], ["id": "b", "label": "Beta"]],
        ]))
        var draft = RequestDraft()
        draft.chooseOption("auto".opaqueID, for: "route".opaqueID, multiple: false, selected: false)
        draft.updateChoiceText("   ", for: "route".opaqueID, custom: true, multiple: false)
        XCTAssertEqual(try single.answer(draft)?["option_ids"].array, [.string("auto")])
        XCTAssertEqual(try single.answer(draft)?["custom_text"], .null)

        draft.updateChoiceText("  Evaluate and pick the best option  ", for: "route".opaqueID, custom: true, multiple: false)
        XCTAssertEqual(draft.selections["route".opaqueID], [])
        XCTAssertEqual(try single.answer(draft)?["option_ids"].array, [])
        XCTAssertEqual(try single.answer(draft)?["custom_text"].string, "Evaluate and pick the best option")

        // Defensive check: even a restored draft carrying both option and custom text never collides on single-select.
        var mixed = draft
        mixed.selections["route".opaqueID] = ["auto".opaqueID]
        XCTAssertEqual(try single.answer(mixed)?["option_ids"].array, [])
        XCTAssertEqual(try single.answer(mixed)?["custom_text"].string, "Evaluate and pick the best option")

        draft.chooseOption("manual".opaqueID, for: "route".opaqueID, multiple: false, selected: false)
        XCTAssertNil(draft.text["route".opaqueID])
        XCTAssertEqual(try single.answer(draft)?["option_ids"].array, [.string("manual")])

        draft.chooseOption("b".opaqueID, for: "checks".opaqueID, multiple: true, selected: false)
        draft.chooseOption("a".opaqueID, for: "checks".opaqueID, multiple: true, selected: false)
        draft.updateChoiceText("Also verify logs", for: "checks".opaqueID, custom: true, multiple: true)
        let multiAnswer = try XCTUnwrap(try multi.answer(draft))
        XCTAssertEqual(multiAnswer["option_ids"].array, [.string("a"), .string("b")])
        XCTAssertEqual(multiAnswer["custom_text"].string, "Also verify logs")
    }

    func testGuidanceNamesMissingRequiredItemsAndPartialBehavior() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let request = try Self.requiredFileReviewRequest()

        var draft = RequestDraft()
        let initial = request.guidance(draft: draft, inspected: [])
        let initialReason = try XCTUnwrap(initial.blockedReason(for: .answer))
        XCTAssertTrue(initialReason.contains("What did you see?"))
        XCTAssertTrue(initialReason.contains("Did it pass?"))
        XCTAssertTrue(initialReason.contains("Upload signed log"))
        XCTAssertTrue(initialReason.contains("Synthetic evidence"))
        XCTAssertEqual(initial.missingQuestionIDs, ["notes".opaqueID, "check".opaqueID])
        XCTAssertEqual(initial.missingFileIDs, ["support".opaqueID])
        XCTAssertNotNil(initial.blockedReason(for: .partial))
        XCTAssertNotNil(initial.blockedReason(for: .clarification))
        XCTAssertNotNil(initial.blockedReason(for: .cannotDo))
        assertGuidanceParity(request, draft: draft, inspected: [], client: fixture.client)

        draft.text["notes".opaqueID] = "Looked at build"
        let partialReady = request.guidance(draft: draft, inspected: [])
        XCTAssertNil(partialReady.blockedReason(for: .partial))
        XCTAssertTrue(partialReady.missingQuestions.contains("Did it pass?"))
        assertGuidanceParity(request, draft: draft, inspected: [], client: fixture.client)
        await fixture.client.close()
    }

    func testGuidanceTracksNotCheckedExplanationAndRequiredEvidence() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let request = try Self.requiredFileReviewRequest()

        var draft = RequestDraft(text: ["notes".opaqueID: "Looked at build"], selections: ["check".opaqueID: ["not_checked".opaqueID]])
        draft.files["support".opaqueID] = [.init(objectID: "obj", objectVersion: 1, sha256: fixtureDigest, name: "log.txt")]
        let needsReason = request.guidance(draft: draft, inspected: [])
        XCTAssertTrue(try XCTUnwrap(needsReason.blockedReason(for: .answer)).contains("Not checked"))
        XCTAssertTrue(try XCTUnwrap(needsReason.blockedReason(for: .partial)).contains("Not checked"))
        assertGuidanceParity(request, draft: draft, inspected: [], client: fixture.client)

        draft.explanation = "Could not inspect on this machine."
        let notCheckedReady = request.guidance(draft: draft, inspected: [])
        XCTAssertNil(notCheckedReady.blockedReason(for: .answer))
        XCTAssertNil(notCheckedReady.blockedReason(for: .clarification))
        XCTAssertNil(notCheckedReady.blockedReason(for: .cannotDo))
        assertGuidanceParity(request, draft: draft, inspected: [], client: fixture.client)

        draft.selections["check".opaqueID] = ["passed".opaqueID]
        let needsInspection = request.guidance(draft: draft, inspected: [])
        XCTAssertTrue(try XCTUnwrap(needsInspection.blockedReason(for: .answer)).contains("Synthetic evidence"))
        assertGuidanceParity(request, draft: draft, inspected: [], client: fixture.client)

        let complete = request.guidance(draft: draft, inspected: Set(request.evidence))
        XCTAssertNil(complete.blockedReason(for: .answer))
        assertGuidanceParity(request, draft: draft, inspected: Set(request.evidence), client: fixture.client)
        await fixture.client.close()
    }

    @MainActor
    func testCommittedPendingResponsesClearDraftWhileSnoozeKeepsDraft() async throws {
        let fixture = try Self.pendingDraftFixture()
        try await fixture.withSession { _ in
            let client = fixture.client
            let desk = RequestDesk.of(client, .init(project: "p".opaqueID, request: "request-1".opaqueID))
            let writer = NativeDraftSource()
            for response in [RequestResponse.partial, .clarification, .cannotDo, .snooze] {
                try await desk.open()
                let request = try XCTUnwrap(desk.request)
                let note = RequestDraft.note
                let seen = desk.draft.history.fields[note]?.version ?? 0
                let words = response == .snooze ? "Finish after deploy" : "Please use plain English"
                XCTAssertTrue(desk.nativeEdit(note.rawValue, .string(words), from: writer.next(), seen: seen).accepted)
                if response == .partial {
                    XCTAssertTrue(desk.edit("route", .string("Use the simplest path"), from: writer.next(), seen: 0).accepted)
                }
                try await desk.flush()
                let beforeSend = try await client.draft(for: request.draftScope)
                XCTAssertNotNil(beforeSend)
                fixture.device.permit()
                let plan = try desk.plan(response)
                let outcome = try await desk.send(plan, permit: desk.reserve(plan))
                let snoozed = response == .snooze
                XCTAssertEqual(outcome, RequestCommitOutcome(resolved: false, clearedDraft: !snoozed, leavesQueue: snoozed))
                let retained = try await client.draft(for: request.draftScope)
                XCTAssertEqual(retained != nil, snoozed)
                XCTAssertEqual(desk.draft.isEmpty, !snoozed)
                XCTAssertEqual(desk.draft.explanation, snoozed ? words : "")
            }
        }
    }

    func testCommittedResponseLeavesTheRightQueue() throws {
        XCTAssertTrue(OwnerRequestGuidance.leavesInbox(
            status: .open, response: .answer, result: .committed("c1", try wire(["id": "r", "state": "answered"]))))
        XCTAssertTrue(OwnerRequestGuidance.leavesInbox(
            status: .open, response: .cancel, result: .committed("c2", try wire(["id": "r", "state": "canceled"]))))
        XCTAssertTrue(OwnerRequestGuidance.leavesInbox(
            status: .snoozed, response: .unsnooze, result: .committed("c3", try wire(["id": "r", "state": "pending", "owner_snoozed": false]))))
        XCTAssertFalse(OwnerRequestGuidance.leavesInbox(
            status: .open, response: .partial, result: .committed("c4", try wire(["id": "r", "state": "pending", "owner_snoozed": false]))))
    }

    private func assertGuidanceParity(
        _ request: OwnerRequest, draft: RequestDraft, inspected: Set<EvidenceTarget>, client: ChecklistClient
    ) {
        let guidance = request.guidance(draft: draft, inspected: inspected)
        for action in RequestResponse.allCases {
            let blocked = guidance.blockedReason(for: action) != nil
            let rejected = (try? request.action(action, draft: draft, inspected: inspected, client: client)) == nil
            XCTAssertEqual(blocked, rejected, "Mismatch for \(action.rawValue)")
        }
    }

    private static func requiredFileReviewRequest() throws -> OwnerRequest {
        var row = requestRow(withReview: true)
        row["file_requests"] = [["id": "support", "kind": "file", "prompt": "Upload signed log", "required": true]]
        return try OwnerRequest(entry: reviewEntry(), request: wire(row), review: wire(reviewContext()))
    }

    private static func pendingDraftFixture() throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/projects/p/requests/request-1":
                OwnerFixture.respond(reply, data: customApprovalRequest())
            case "/v1/commands/human_request_answer":
                let partial = request.fields["partial"] as? Bool == true || request.fields["response"] as? String != "answered"
                OwnerFixture.accept(request, using: service, reply, data: [
                    "id": "request-1", "state": partial ? "pending" : "answered", "complete": !partial,
                    "response": ["id": "resp-1", "origin": "human_ui"],
                ])
            case "/v1/commands/human_request_snooze":
                OwnerFixture.accept(request, using: service, reply, data: [
                    "id": "request-1", "state": "pending", "owner_snoozed": true,
                ])
            default: return false
            }
            return true
        }
    }

    private static func customApprovalRequest() -> [String: Any] {
        [
            "id": "request-1", "project_id": "p", "task_id": "t", "title": "Approve renewal setup",
            "revision": 1, "form_revision": 1, "form_identity": "form-1", "state": "pending",
            "owner_actions": ["answer", "partial", "clarification", "cannot_do", "snooze", "cancel"],
            "questions": [
                ["id": "route", "type": "choice", "prompt": "Choose rollout route", "required": true,
                 "multiple": false, "allow_custom": true,
                 "options": [["id": "auto", "label": "Automatic"], ["id": "manual", "label": "Manual"]]],
                ["id": "approve", "type": "approval", "prompt": "Approve secret store change", "required": true],
            ],
            "file_requests": [],
        ]
    }
}
