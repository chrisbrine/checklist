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
        XCTAssertTrue(try XCTUnwrap(partialReady.menuSubtitle(for: .partial)).contains("keeps this request open"))
        XCTAssertTrue(partialReady.confirmationMessage(for: .partial, title: request.title, formRevision: 7).contains("Did it pass?"))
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

    func testCommittedPendingResponsesClearDraftWhileSnoozeKeepsDraft() async throws {
        let fixture = try Self.pendingDraftFixture()
        try await fixture.withSession { scope in
            let client = fixture.client
            let request = try await OwnerRequest.read(client, entry: InboxEntry(wire(fixtureEntry("request", "request-1"))))
            for response in [RequestResponse.partial, .clarification, .cannotDo] {
                var draft = RequestDraft(explanation: "Please use plain English")
                draft.chooseOption("auto".opaqueID, for: "route".opaqueID, multiple: false, selected: false)
                draft.updateChoiceText("Use the simplest path", for: "route".opaqueID, custom: true, multiple: false)
                try await request.persistDraft(draft, using: client)
                let beforeSend = try await client.draft(for: request.draftScope)
                XCTAssertNotNil(beforeSend)
                fixture.device.permit()
                let result = try await request.action(response, draft: draft, inspected: [], client: client)
                    .send(using: client, scope: scope, feature: .init(scope: request.draftScope))
                let (outcome, cleared) = try await request.finishCommitted(result, response: response, draft: draft, using: client)
                draft = cleared
                XCTAssertEqual(outcome, RequestCommitOutcome(resolved: false, clearedDraft: true, leavesQueue: false))
                let afterSend = try await client.draft(for: request.draftScope)
                XCTAssertTrue(draft.isEmpty && afterSend == nil)
                let notice = request.guidance(draft: draft, inspected: []).stayOpenMessage(after: response)
                XCTAssertTrue(notice.contains("Your sent inputs were cleared") && notice.contains("Approve secret store change"))
            }
            var snoozeDraft = RequestDraft(explanation: "Finish after deploy")
            try await request.persistDraft(snoozeDraft, using: client)
            fixture.device.permit()
            let snoozed = try await request.action(.snooze, draft: snoozeDraft, inspected: [], client: client)
                .send(using: client, scope: scope, feature: .init(scope: request.draftScope))
            let (snoozeOutcome, kept) = try await request.finishCommitted(snoozed, response: .snooze, draft: snoozeDraft, using: client)
            snoozeDraft = kept
            let retained = try await client.draft(for: request.draftScope)
            XCTAssertEqual(snoozeOutcome, RequestCommitOutcome(resolved: false, clearedDraft: false, leavesQueue: true))
            XCTAssertTrue(snoozeDraft.explanation == "Finish after deploy" && retained != nil)
        }
    }

    @MainActor
    func testOpenQueueSelectionClearsWhenResolvedRequestLeavesInbox() async throws {
        let phase = Record<String>()
        phase.add("open")
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/workspace" else { return false }
            let current = phase.values.last ?? "open"
            if current == "error" {
                reply.json(503, ["error": ["code": "TEMPORARILY_UNAVAILABLE", "details": [:]]])
                return true
            }
            let rows: [[String: Any]] = current == "open" ? [fixtureEntry("request", "req-1"), fixtureEntry("request", "req-2")]
                : [fixtureEntry("request", "req-2")]
            OwnerFixture.respond(reply, data: ["owner_inbox": [
                "version": 1, "status": "open", "actionable_count": rows.count,
                "rows": rows, "has_more": false, "next_cursor": NSNull(),
            ]])
            return true
        }
        try await fixture.withSession { _ in
            let inbox = OwnerInboxModel()
            inbox.setOpen(true)
            try await inbox.read(using: fixture.client)
            let first = try XCTUnwrap(inbox.entries.first { $0.id.id == "req-1" })
            XCTAssertTrue(inbox.keepsSelection(first))

            // While reloading after invalidate, keep current selection until fresh entries land.
            inbox.invalidate()
            XCTAssertTrue(inbox.keepsSelection(first))

            // Transient failure does not drop the open detail selection.
            phase.add("error")
            try await inbox.read(using: fixture.client)
            XCTAssertTrue(inbox.keepsSelection(first))

            // Once Open entries reload without req-1 (answered, canceled, or snoozed), clear selection.
            phase.add("resolved")
            try await inbox.read(using: fixture.client)
            XCTAssertFalse(inbox.keepsSelection(first))
            let second = try XCTUnwrap(inbox.entries.first { $0.id.id == "req-2" })
            XCTAssertTrue(inbox.keepsSelection(second))
            // Approvals (pairing handoff code) and Media (receipt acknowledgement) stay open until dismissed.
            XCTAssertTrue(inbox.keepsSelection(try InboxEntry(wire(fixtureEntry("approval", "app-1")))))
            XCTAssertTrue(inbox.keepsSelection(try InboxEntry(wire(mediaEntry("media-1")))))
        }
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
