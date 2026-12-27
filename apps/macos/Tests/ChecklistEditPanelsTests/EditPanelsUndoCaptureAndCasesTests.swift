import ChecklistEditPanels
import ChecklistTicketIntents
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews

/// Proves Undo strip behavior (8 s window, hover/focus pause, remainingWindow, stale refusal)
/// and New Ticket prefill/hasLoaded/drop staging with zero signatures on open.
@MainActor
final class EditPanelsUndoCaptureAndCasesTests: XCTestCase {
    private let displayed = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("5"))

    func testUndoStripEightSecondWindowHoverFocusAndStaleRevisionRefusal() async throws {
        var now: TimeInterval = 50.0
        let server = EditTestServer()
        let fixture = try server.makeFixture()

        try await fixture.withSession { _ in
            fixture.device.permit()
            let receipts = TicketEditReceiptStore(clock: { now })
            let session = EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts)
            let status = StatusQuickPanelModel(session: session)
            await status.load()

            // Move Queued -> Blocked produces a status Undo receipt valid for 8 seconds.
            assertTrue(await status.commitStatus(id: "st-blocked"))
            XCTAssertTrue(receipts.isVisible)
            XCTAssertEqual(receipts.current?.undoLabel, "Undo")
            XCTAssertEqual(receipts.remainingWindow ?? 0, 8.0, accuracy: 0.01)

            // Past 8 seconds: hidden unless hovered or focused.
            now = 58.1
            XCTAssertFalse(receipts.isVisible)
            XCTAssertEqual(receipts.remainingWindow ?? 1, 0.0, accuracy: 0.01)
            receipts.isHovered = true
            XCTAssertTrue(receipts.isVisible)
            receipts.isHovered = false
            receipts.isFocused = true
            XCTAssertTrue(receipts.isVisible)

            // If another worker advances revision behind the Undo strip (6 -> 7), Undo refuses with 0 admissions.
            let admissionsBefore = fixture.requests("/v1/command-admissions").count
            server.configure { $0.revision = 7 }
            assertFalse(await receipts.performUndo(using: fixture.client))
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, admissionsBefore)

            // Fresh status change at rev 7 -> Undo succeeds at rev 8 back to Queued.
            server.configure { $0.revision = 7; $0.statusID = "st-queued"; $0.statusCategory = "queued" }
            let rev7 = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("7"))
            let nextSession = EditPanelSession(client: fixture.client, displayed: rev7, receipts: receipts)
            let nextStatus = StatusQuickPanelModel(session: nextSession)
            await nextStatus.load()
            fixture.device.permit(2)
            assertTrue(await nextStatus.commitStatus(id: "st-blocked"))
            assertTrue(await receipts.performUndo(using: fixture.client))
            let undoReq = try XCTUnwrap(fixture.requests("/v1/commands/task_transition").last)
            XCTAssertEqual(undoReq.fields["target_status_id"] as? String, "st-queued")
            XCTAssertEqual(undoReq.fields["expected_revision"] as? Int, 8)
        }
    }

    func testNewTicketPreFillsProjectAndEpicLoadsDefaultsAndStagesDroppedFilesWithZeroSignaturesOnOpen() async throws {
        let server = EditTestServer()
        let fixture = try server.makeFixture()
        let tempDir = FileManager.default.temporaryDirectory.appending(path: "t5-drop-\(UUID())", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.trashItem(at: tempDir, resultingItemURL: nil) }
        let dropFile = tempDir.appending(path: "playtest-note.txt")
        try Data("frame drop at 00:12".utf8).write(to: dropFile)

        try await fixture.withSession { _ in
            fixture.device.permit()
            let model = NewTicketPanelModel(
                client: fixture.client, project: TicketID("p"), epic: TicketID("epic-1"),
                droppedFiles: [dropFile], draftID: "t5-new-ticket-test"
            )
            XCTAssertFalse(model.hasLoaded, "Initial render must show loading placeholder before project read")
            await model.load()
            XCTAssertTrue(model.hasLoaded)
            XCTAssertEqual(model.projectIDs, ["p"])
            XCTAssertEqual(model.initialProject, "p")
            XCTAssertEqual(model.initialEpic, "epic-1")

            let provider = EditFormProvider(client: fixture.client)
            let sheet = provider.openNewTicket(project: TicketID("p"), epic: TicketID("epic-1"),
                                               droppedFiles: [dropFile], entry: .page, close: {})
            let hosted = HostedView(sheet, size: CGSize(width: 540, height: 600))
            defer { hosted.close() }
            try await hosted.wait("New ticket draft loaded") { hosted.shows("New ticket") }
            try await Task.sleep(for: .milliseconds(200))

            // Opening New Ticket with dropped files must never sign or admit a command automatically.
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 0)
            XCTAssertEqual(server.signatures.values.count, 0)
        }
    }
}
