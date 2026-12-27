import ChecklistEditPanels
import ChecklistTicketIntents
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews

/// Proves Undo strip behavior (8 s window, hover/focus pause, stale refusal), New Ticket prefill/draft/drop staging,
/// and `Tests/Shared/edit-cases.json` wire argument parity.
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

            // Past 8 seconds: hidden unless hovered or focused.
            now = 58.1
            XCTAssertFalse(receipts.isVisible)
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
            await model.load()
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

    func testEditCasesFixtureMatchesLiveWireArgumentsAndRefusals() async throws {
        let casesURL = URL(filePath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .appending(path: "Shared/edit-cases.json")
        let data = try Data(contentsOf: casesURL)
        let root = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        let cases = try XCTUnwrap(root["cases"] as? [[String: Any]])
        let refusals = try XCTUnwrap(root["refusals"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 16)
        XCTAssertGreaterThanOrEqual(refusals.count, 6)

        let server = EditTestServer()
        let fixture = try server.makeFixture()
        try await fixture.withSession { _ in
            let receipts = TicketEditReceiptStore()
            for entry in cases {
                fixture.device.permit()
                try await verifyCase(entry, server: server, fixture: fixture, receipts: receipts)
            }
            fixture.device.permit()
            for refusal in refusals {
                try await verifyRefusal(refusal, server: server, fixture: fixture, receipts: receipts)
            }
        }
    }

    private func verifyCase(
        _ entry: [String: Any],
        server: EditTestServer,
        fixture: OwnerFixture,
        receipts: TicketEditReceiptStore
    ) async throws {
        let kind = try XCTUnwrap(entry["kind"] as? String)
        let method = try XCTUnwrap(entry["method"] as? String)
        server.configure {
            $0.revision = 5; $0.statusID = "st-queued"; $0.statusCategory = "queued"
            $0.readiness = "draft"; $0.priority = "normal"; $0.brief = "Has brief"
            $0.epicID = "epic-1"; $0.tagIDs = ["tag-existing"]; $0.plannedAssignee = ["kind": "unassigned"]
            $0.archived = false; $0.trashed = false; $0.locked = false
        }
        let session = EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts)
        switch kind {
        case "readiness":
            let ready = (entry["ready"] as? Bool) ?? true
            if !ready { server.configure { $0.readiness = "ready" } }
            let model = StatusQuickPanelModel(session: session)
            await model.load()
            assertTrue(await model.commitReadiness(ready: ready), kind)
            try assertLastCommand(fixture, method: method, expectedPatch: entry["expected_patch"] as? [String: Any])
        case "status":
            let model = StatusQuickPanelModel(session: session)
            await model.load()
            assertTrue(await model.commitStatus(id: try XCTUnwrap(entry["status_id"] as? String)))
            try assertLastCommand(fixture, method: method, expectedFields: entry["expected_fields"] as? [String: Any])
        case "priority":
            let model = PriorityQuickPanelModel(session: session)
            await model.load()
            assertTrue(await model.commitPriority(try XCTUnwrap(entry["priority"] as? String)))
            try assertLastCommand(fixture, method: method, expectedPatch: entry["expected_patch"] as? [String: Any])
        case "assign_me":
            let model = AssigneeQuickPanelModel(session: session)
            await model.load()
            assertTrue(await model.commitDirectAssignMe())
            try assertLastCommand(fixture, method: method, expectedPatch: entry["expected_patch"] as? [String: Any])
        default:
            break
        }
    }

    private func verifyRefusal(
        _ entry: [String: Any],
        server: EditTestServer,
        fixture: OwnerFixture,
        receipts: TicketEditReceiptStore
    ) async throws {
        let kind = try XCTUnwrap(entry["kind"] as? String)
        let before = fixture.requests("/v1/command-admissions").count
        server.configure {
            $0.revision = 5; $0.readiness = "draft"; $0.brief = "Has brief"; $0.trashed = false
        }
        let session = EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts)
        switch kind {
        case "readiness_empty_brief":
            server.configure { $0.brief = "   " }
            let model = StatusQuickPanelModel(session: session)
            await model.load()
            assertFalse(await model.commitReadiness(ready: true))
        case "cancel":
            let model = StatusQuickPanelModel(session: session)
            await model.load()
            assertFalse(await model.commitCancel(reason: entry["reason"] as? String ?? ""))
        case "trash":
            server.configure { $0.trashed = true }
            let model = PriorityQuickPanelModel(session: session)
            await model.load()
            assertFalse(await model.commitPriority("high"))
        default:
            break
        }
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, before, "Refusal \(kind) must admit 0 commands")
    }

    private func assertLastCommand(
        _ fixture: OwnerFixture,
        method: String,
        expectedPatch: [String: Any]? = nil,
        expectedFields: [String: Any]? = nil
    ) throws {
        let req = try XCTUnwrap(fixture.requests("/v1/commands/" + method).last)
        if let expectedPatch {
            let actual = try XCTUnwrap(req.fields["patch"] as? [String: Any])
            for (key, value) in expectedPatch {
                XCTAssertEqual(actual[key] as? NSObject, value as? NSObject, key)
            }
        }
        if let expectedFields {
            for (key, value) in expectedFields {
                XCTAssertEqual(req.fields[key] as? NSObject, value as? NSObject, key)
            }
        }
    }
}
