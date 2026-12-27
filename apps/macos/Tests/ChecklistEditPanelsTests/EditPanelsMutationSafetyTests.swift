@testable import ChecklistEditPanels
import ChecklistTicketIntents
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews

/// Proves stale ticket revision refusal (on open & behind open panel), Cancel/Reopen reason enforcement,
/// Priority/Tags/Gemini Assignee/Primary Epic quick panels, and held-reply single admission & recovery.
@MainActor
final class EditPanelsMutationSafetyTests: XCTestCase {
    private let displayed = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("5"))

    func testKeptAssignmentReplacesUncertaintyBeforeSheetCloses() async throws {
        try await EditTestServer().withPermittedSession { fixture, receipts in
            let id = WatchID("p", "t1")
            receipts.recordUncertain(target: id, commandID: "pending")
            var atClose: TicketEditReceipt?
            let session = EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts,
                                           callbacks: ({}, { atClose = receipts.current }))
            AssigneeQuickPanelModel(session: session).finishKeptDraft(notice: "Ticket updated.")
            guard case .committed(let target, let message, let undo, _) = atClose else {
                return XCTFail("The sheet closed before updating the receipt")
            }
            XCTAssertEqual(target, id)
            XCTAssertEqual(message, "Ticket updated.")
            XCTAssertNil(undo)
        }
    }

    func testStaleTicketRevisionRefusedOnOpenAndBehindOpenPanelWithZeroAdmissions() async throws {
        let server = EditTestServer()
        let fixture = try server.makeFixture()

        try await fixture.withSession { _ in
            fixture.device.permit()
            let receipts = TicketEditReceiptStore()

            // 1. Ticket already advanced to revision 6 before panel opens -> refused on open.
            server.configure { $0.revision = 6 }
            let staleSession = EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts)
            let stalePriority = PriorityQuickPanelModel(session: staleSession)
            await stalePriority.load()
            XCTAssertNotNil(staleSession.staleMessage)
            XCTAssertFalse(staleSession.canMutate)
            assertFalse(await stalePriority.commitPriority("high"))
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 0)

            // 2. Ticket matches rev 5 on open, then changes to rev 6 BEHIND open panel -> pre-sign refuses (0 admissions).
            server.configure { $0.revision = 5 }
            let liveSession = EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts)
            let statusModel = StatusQuickPanelModel(session: liveSession)
            await statusModel.load()
            XCTAssertTrue(liveSession.canMutate)

            server.configure { $0.revision = 6 }
            assertFalse(await statusModel.commitReadiness(ready: true))
            XCTAssertNotNil(liveSession.issue)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 0)
            XCTAssertEqual(server.signatures.values.count, 0)
        }
    }

    func testCancelAndReopenEnforceNonEmptyReasonAndCommitValidReasons() async throws {
        let server = EditTestServer()

        try await server.withStatusModel(displayed: displayed) { fixture, receipts, model in
            // Blank and oversized Cancel reasons are refused before admission.
            assertFalse(await model.commitCancel(reason: "   \n"))
            assertFalse(await model.commitCancel(reason: String(repeating: "x", count: 4_001)))
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 0)

            // Valid Cancel commits exact action + reason.
            assertTrue(await model.commitCancel(reason: "Superseded by CL-918"))
            let cancelReq = try XCTUnwrap(fixture.requests("/v1/commands/task_transition").last)
            XCTAssertEqual(cancelReq.fields["action"] as? String, "cancel")
            XCTAssertEqual(cancelReq.fields["reason"] as? String, "Superseded by CL-918")

            // Reopen on canceled ticket (now rev 6) refuses blank reason and commits valid reason.
            let rev6 = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("6"))
            let reopenSession = EditPanelSession(client: fixture.client, displayed: rev6, receipts: receipts)
            let reopenModel = StatusQuickPanelModel(session: reopenSession)
            await reopenModel.load()
            XCTAssertTrue(reopenModel.canReopen)
            assertFalse(await reopenModel.commitReopen(reason: "  "))
            XCTAssertEqual(fixture.requests("/v1/commands/task_transition").count, 1)

            fixture.device.permit()
            assertTrue(await reopenModel.commitReopen(reason: "Reproduced in release build"))
            let reopenReq = try XCTUnwrap(fixture.requests("/v1/commands/task_transition").last)
            XCTAssertEqual(reopenReq.fields["action"] as? String, "reopen")
            XCTAssertEqual(reopenReq.fields["reason"] as? String, "Reproduced in release build")
        }
    }

    func testPriorityTagsAndGeminiAssigneeQuickPanelsSignExactArguments() async throws {
        let server = EditTestServer()
        let fixture = try server.makeFixture()

        try await fixture.withSession { _ in
            fixture.device.permit()
            let receipts = TicketEditReceiptStore()

            // Tags quick panel: retired tag hidden unless assigned; add UI tag.
            let tagsSession = EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts)
            let tagsModel = TagsQuickPanelModel(session: tagsSession)
            await tagsModel.load()
            XCTAssertEqual(tagsModel.tagRows.map(\.id), ["tag-existing", "tag-ui"])
            tagsModel.setSelected(tagID: "tag-ui", on: true)
            assertTrue(await tagsModel.commitTags())
            let tagPatch = try XCTUnwrap(fixture.requests("/v1/commands/task_edit").last?.fields["patch"] as? [String: Any])
            XCTAssertEqual(tagPatch["tag_ids"] as? [String], ["tag-existing", "tag-ui"])

            // Assignee quick panel at rev 6: includes Gemini worker, refuses empty reason, signs Gemini payload.
            let rev6 = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("6"))
            let assignSession = EditPanelSession(client: fixture.client, displayed: rev6, receipts: receipts)
            let assignModel = AssigneeQuickPanelModel(session: assignSession)
            await assignModel.load()
            XCTAssertTrue(assignModel.canDirectAssignMe, "Unassigned ticket supports 2-press Assign to Me")
            XCTAssertTrue(assignModel.workers.contains { $0.id == "sess-gemini-1" && $0.provider == "gemini" })
            XCTAssertFalse(assignModel.workers.contains { $0.id == "sess-ended" })

            XCTAssertTrue(assignModel.selectWorker(id: "sess-gemini-1"))
            XCTAssertTrue(assignModel.requiresReason)
            assertFalse(await assignModel.commitSelection(), "Gemini worker assignment must require a reason")
            XCTAssertEqual(fixture.requests("/v1/commands/task_edit").count, 1)

            assignModel.reason = "Assign to active Gemini worker"
            fixture.device.permit()
            assertTrue(await assignModel.commitSelection())
            let assignPatch = try XCTUnwrap(fixture.requests("/v1/commands/task_edit").last?.fields["patch"] as? [String: Any])
            let planned = try XCTUnwrap(assignPatch["planned_assignee"] as? [String: Any])
            XCTAssertEqual(planned["kind"] as? String, "agent")
            XCTAssertEqual(planned["provider"] as? String, "gemini")
            XCTAssertEqual(planned["session_id"] as? String, "sess-gemini-1")
            XCTAssertEqual(assignPatch["assignment_reason"] as? String, "Assign to active Gemini worker")
        }
    }

    func testPrimaryEpicPagedPickerConfirmedMoveAndBehindPanelStaleRefusal() async throws {
        let server = EditTestServer()

        try await server.withPermittedSession { fixture, receipts in
            let model = await loadEpicModel(fixture: fixture, displayed: displayed, receipts: receipts)
            XCTAssertEqual(model.epics.map(\.id), ["epic-2"])
            XCTAssertEqual(model.nextCursor, "page-2")

            await model.loadMore()
            XCTAssertEqual(model.epics.map(\.id), ["epic-2", "epic-3"])
            await model.prepareMove(to: "epic-2")
            XCTAssertNotNil(model.confirmationText)

            // Ticket changes behind open Epic panel -> confirmMove refuses before admission.
            server.configure { $0.revision = 6 }
            assertFalse(await model.confirmMove())
            XCTAssertNotNil(model.staleMessage)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 0)

            // Fresh open at rev 6 commits exact group_membership move.
            let rev6 = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("6"))
            let freshModel = await loadEpicModel(fixture: fixture, displayed: rev6, receipts: receipts)
            await freshModel.prepareMove(to: "epic-2")
            assertTrue(await freshModel.confirmMove())
            let moveReq = try XCTUnwrap(fixture.requests("/v1/commands/group_membership").last)
            XCTAssertEqual(moveReq.fields["action"] as? String, "move")
            XCTAssertEqual(moveReq.fields["epic_id"] as? String, "epic-2")
            XCTAssertEqual(moveReq.fields["from_epic_id"] as? String, "epic-1")
            XCTAssertEqual(moveReq.fields["expected_task_revision"] as? Int, 6)
        }
    }

    func testHeldReplySingleAdmissionAndCheckReceiptRecovery() async throws {
        let server = EditTestServer()
        let fixture = try server.makeFixture()

        try await fixture.withSession { _ in
            fixture.device.permit()
            let receipts = TicketEditReceiptStore()
            let session = EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts)
            let priority = PriorityQuickPanelModel(session: session)
            await priority.load()

            // Hold command reply and drop it with 503 after recording on server.
            server.configure { $0.failNextCommandWith503 = true }
            server.heldCommands.hold()
            let firstPress = Task { await priority.commitPriority("urgent") }
            try await waitUntil { server.heldCommands.isAsked }

            // Second press while first is held must NOT create a second admission.
            let secondResult = await priority.commitPriority("urgent")
            XCTAssertFalse(secondResult)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)

            server.heldCommands.goOn()
            let firstResult = await firstPress.value
            XCTAssertFalse(firstResult, "503 reply leaves command pending for receipt check")
            XCTAssertNotNil(session.pendingID)

            // Check receipt settles the exact original command_id with zero extra admissions.
            assertTrue(await session.retryPending())
            XCTAssertNil(session.pendingID)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
            XCTAssertEqual(fixture.requests("/v1/commands/task_edit").count, 1)
        }
    }

    func testPrimaryEpicHeld503MoveRecoversAndRetiresViaUndoStripCheckReceipt() async throws {
        let server = EditTestServer()

        try await server.withPermittedSession { fixture, receipts in
            let model = await loadEpicModel(fixture: fixture, displayed: displayed, receipts: receipts)
            await model.prepareMove(to: "epic-2")

            // Drop the group_membership reply with 503 after recording on server.
            server.configure { $0.failNextCommandWith503 = true }
            assertFalse(await model.confirmMove())
            XCTAssertTrue(model.hasPending)
            guard case .uncertain(_, let pendingID, _) = receipts.current else {
                return XCTFail("Expected uncertain receipt after 503 Primary Epic move")
            }
            let pendingBefore = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(pendingBefore.count, 1)

            // Pressing "Check receipt" on the bottom Undo strip must poll, settle, and retire the group command.
            var refreshed = false
            assertTrue(await receipts.checkReceipt(using: fixture.client, onRefresh: { refreshed = true }))
            XCTAssertTrue(refreshed)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
            XCTAssertEqual(fixture.requests("/v1/commands/group_membership").count, 1)
            XCTAssertGreaterThanOrEqual(fixture.requests("/v1/commands/" + pendingID).count, 1)
            let pendingAfter = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(pendingAfter.count, 0, "Pending group_membership command must be retired")
            if case .committed(_, let message, _, _) = receipts.current {
                XCTAssertEqual(message, "Primary Epic updated.")
            } else {
                XCTFail("Expected committed receipt after Primary Epic receipt check")
            }
        }
    }

    func testNonNumericDisplayedRevisionFailsClosedWithZeroAdmissions() async throws {
        let server = EditTestServer()
        let fixture = try server.makeFixture()
        let malformed = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("not-a-number"))

        try await fixture.withSession { _ in
            fixture.device.permit()
            let receipts = TicketEditReceiptStore()
            let session = EditPanelSession(client: fixture.client, displayed: malformed, receipts: receipts)
            let priority = PriorityQuickPanelModel(session: session)
            await priority.load()
            XCTAssertNotNil(session.staleMessage)
            XCTAssertFalse(session.canMutate)
            assertFalse(await priority.commitPriority("high"))

            let epicModel = PrimaryEpicQuickPanelModel(session: EditPanelSession(
                client: fixture.client, displayed: malformed, receipts: receipts
            ))
            await epicModel.load()
            XCTAssertNotNil(epicModel.staleMessage)
            assertFalse(await epicModel.confirmMove())
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 0)
        }
    }

    private func loadEpicModel(
        fixture: OwnerFixture,
        displayed: DisplayedRevision,
        receipts: TicketEditReceiptStore
    ) async -> PrimaryEpicQuickPanelModel {
        let session = EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts)
        let model = PrimaryEpicQuickPanelModel(session: session)
        await model.load()
        return model
    }

    private func waitUntil(timeout: Duration = .seconds(5), _ check: () -> Bool) async throws {
        let deadline = ContinuousClock.now + timeout
        while !check() {
            guard ContinuousClock.now < deadline else {
                XCTFail("Timed out waiting for held command")
                throw CancellationError()
            }
            try await Task.sleep(for: .milliseconds(15))
        }
    }
}
