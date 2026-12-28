import AppKit
import ChecklistEditPanels
import ChecklistTicketIntents
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews

@MainActor
private struct CaseRunnerContext {
    let displayed: DisplayedRevision
    let server: EditTestServer
    let fixture: OwnerFixture
    let receipts: TicketEditReceiptStore

    func reset() {
        server.configure {
            $0.revision = 5; $0.statusID = "st-queued"; $0.statusName = "Queued"; $0.statusCategory = "queued"
            $0.readiness = "draft"; $0.priority = "normal"; $0.brief = "Has brief"
            $0.epicID = "epic-1"; $0.tagIDs = ["tag-existing"]; $0.plannedAssignee = ["kind": "unassigned"]
            $0.archived = false; $0.trashed = false; $0.locked = false; $0.failNextCommandWith503 = false
        }
        receipts.dismiss()
    }

    func session() -> EditPanelSession {
        EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts)
    }

    /// Exercise the real panel action twice while the first signed command is still in the journal.
    func pressTwice(_ kind: String, _ press: @escaping @MainActor () async -> Bool) async throws {
        let admissions = fixture.requests("/v1/command-admissions").count
        fixture.device.permit()
        let first = try await server.heldCommands.whileHeld(press) {
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(pending.count, 1, kind)
            assertFalse(await press(), kind)
            let stillPending = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(stillPending, pending, kind)
        }
        XCTAssertTrue(first, kind)
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, admissions + 1, kind)
        let settled = try await fixture.client.pendingCommandIDs()
        XCTAssertTrue(settled.isEmpty, kind)
    }

    /// A hosted press starts a task. Wait for the button to disable and the signed request to settle.
    private func repeatButton(_ button: String, in hosted: HostedView) async throws {
        try await hosted.wait(button) { hosted.isEnabled(button) }
        let admissions = fixture.requests("/v1/command-admissions").count
        try await server.heldCommands.whileHeld({ try await hosted.press(button) }) {
            try await hosted.wait("disabled \(button)") { !hosted.isEnabled(button) }
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(pending.count, 1, button)
            hosted.pressNow(button)
            let repeated = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(repeated, pending, button)
        }
        let deadline = ContinuousClock.now + .seconds(5)
        while !(try await fixture.client.pendingCommandIDs()).isEmpty {
            guard ContinuousClock.now < deadline else { throw CancellationError() }
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, admissions + 1, button)
    }

    func runUndo() async throws {
        let button = try XCTUnwrap(receipts.current?.undoLabel)
        var refreshes = 0
        let strip = TicketUndoStripView(store: receipts, client: fixture.client, entry: .native, onRefresh: { refreshes += 1 })
        let hosted = HostedView(strip, size: CGSize(width: 520, height: 100))
        defer { hosted.close() }
        try await repeatButton(button, in: hosted)
        try await hosted.wait("one confirmed Undo") { refreshes == 1 }
    }

    func runArchivePreview() async throws {
        let before = fixture.requests("/v1/commands/attachment_cleanup_preview").count
        fixture.device.permit(2)
        let hosted = try hostArchiveSheet()
        defer { hosted.close() }
        // The native sheet opens with an automatic preview. Exercise the explicit refresh next.
        try await repeatButton("Refresh preview", in: hosted)
        XCTAssertEqual(fixture.requests("/v1/commands/attachment_cleanup_preview").count, before + 2)
    }

    func runArchiveKeep() async throws {
        let before = fixture.requests("/v1/commands/task_archive").count
        fixture.device.permit(2)
        let hosted = try hostArchiveSheet()
        defer { hosted.close() }
        try await repeatButton("Archive and keep files", in: hosted)
        try await hosted.wait("archive committed and receipt recorded") {
            fixture.requests("/v1/commands/task_archive").count == before + 1
                && receipts.current?.undoLabel == "Undo archive"
        }
    }

    func runUnarchive(reason: String) async throws {
        server.configure { $0.archived = true }
        let before = fixture.requests("/v1/commands/task_archive").count
        fixture.device.permit()
        let hosted = try hostArchiveSheet()
        defer { hosted.close() }
        try await hosted.wait("unarchive reason field") { !hosted.views(NSTextField.self).filter(\.isEditable).isEmpty }
        let field = try XCTUnwrap(hosted.views(NSTextField.self).filter(\.isEditable).first)
        typeIntoField(reason, field: field)
        try await repeatButton("Unarchive", in: hosted)
        try await hosted.wait("unarchive committed") {
            fixture.requests("/v1/commands/task_archive").count == before + 1
        }
    }

    func runCaptureKind(kindTitle: String, keys: [String], values: [String: String]) async throws {
        let before = fixture.requests("/v1/commands/task_create").count
        fixture.device.permit()
        let model = NewTicketPanelModel(
            client: fixture.client, project: TicketID("p"), epic: TicketID("epic-1"), draftID: "case-\(UUID().uuidString)"
        )
        let hosted = HostedView(NewTicketPanelHost(model: model, entry: .native, close: {}), size: CGSize(width: 540, height: 640))
        defer { hosted.close() }
        try await hosted.wait("capture form ready") { hosted.views(NSTextField.self).filter(\.isEditable).count >= 2 }
        try await hosted.pick(kindTitle, from: "Work")
        try await hosted.wait("starter fields shown") { hosted.views(NSTextField.self).filter(\.isEditable).count >= 2 + keys.count }
        let editable = hosted.views(NSTextField.self).filter(\.isEditable)
        typeIntoField("Capture \(kindTitle) title", field: editable[0])
        for (idx, key) in keys.enumerated() { typeIntoField(values[key] ?? "", field: editable[idx + 1]) }
        try await repeatButton("Create Draft", in: hosted)
        try await hosted.wait("task_create committed") {
            fixture.requests("/v1/commands/task_create").count == before + 1
        }
    }

    func assertLastCommand(method: String, expectedPatch: [String: Any]?, expectedFields: [String: Any]?) throws {
        let req = try XCTUnwrap(fixture.requests("/v1/commands/" + method).last)
        if let expectedPatch {
            let actual = try XCTUnwrap(req.fields["patch"] as? [String: Any])
            for (key, value) in expectedPatch { XCTAssertEqual(actual[key] as? NSObject, value as? NSObject, key) }
        }
        if let expectedFields {
            for (key, value) in expectedFields { XCTAssertEqual(req.fields[key] as? NSObject, value as? NSObject, key) }
        }
    }

    private func hostArchiveSheet() throws -> HostedView {
        let form = try XCTUnwrap(EditFormProvider(client: fixture.client, receipts: receipts).form(
            for: .ticketForm(.init(target: displayed, form: .archive)), entry: .native, close: {}
        ))
        return HostedView(form, size: CGSize(width: 520, height: 420))
    }
}

/// Proves 100% live wire parity for all 18 cases and all 6 refusals in `Tests/Shared/edit-cases.json`.
@MainActor
final class EditPanelsCasesParityTests: XCTestCase {
    private let displayed = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("5"))

    func testEditCasesFixtureMatchesAll18LiveWireCasesAndAll6Refusals() async throws {
        let casesURL = URL(filePath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .appending(path: "Shared/edit-cases.json")
        let root = try XCTUnwrap(try JSONSerialization.jsonObject(with: try Data(contentsOf: casesURL)) as? [String: Any])
        let cases = try XCTUnwrap(root["cases"] as? [[String: Any]])
        let refusals = try XCTUnwrap(root["refusals"] as? [[String: Any]])
        XCTAssertEqual(cases.count, 18)
        XCTAssertEqual(refusals.count, 6)

        let server = EditTestServer()
        let fixture = try server.makeFixture()
        try await fixture.withSession { _ in
            let ctx = CaseRunnerContext(displayed: displayed, server: server, fixture: fixture, receipts: TicketEditReceiptStore())
            for entry in cases { try await verifyCase(entry, ctx: ctx) }
            fixture.device.permit()
            for refusal in refusals { try await verifyRefusal(refusal, ctx: ctx) }
        }
    }

    private func verifyCase(_ entry: [String: Any], ctx: CaseRunnerContext) async throws {
        let kind = try XCTUnwrap(entry["kind"] as? String)
        let method = try XCTUnwrap(entry["method"] as? String)
        ctx.reset()
        var ran = try await runQuickCase(kind, entry: entry, ctx: ctx)
        if !ran { ran = try await runAssignOrEpicCase(kind, entry: entry, ctx: ctx) }
        if !ran { ran = try await runArchiveUndoOrCaptureCase(kind, entry: entry, ctx: ctx) }
        XCTAssertTrue(ran, "Unhandled edit-cases.json kind: \(kind)")
        try ctx.assertLastCommand(method: method, expectedPatch: entry["expected_patch"] as? [String: Any],
                                  expectedFields: entry["expected_fields"] as? [String: Any])
    }

    private func runQuickCase(_ kind: String, entry: [String: Any], ctx: CaseRunnerContext) async throws -> Bool {
        switch kind {
        case "readiness":
            let ready = (entry["ready"] as? Bool) ?? true
            if !ready { ctx.server.configure { $0.readiness = "ready" } }
            let model = StatusQuickPanelModel(session: ctx.session())
            await model.load()
            try await ctx.pressTwice(kind) { await model.commitReadiness(ready: ready) }
        case "status":
            let model = StatusQuickPanelModel(session: ctx.session())
            await model.load()
            let status = try XCTUnwrap(entry["status_id"] as? String)
            try await ctx.pressTwice(kind) { await model.commitStatus(id: status) }
        case "cancel":
            let model = StatusQuickPanelModel(session: ctx.session())
            await model.load()
            let reason = try XCTUnwrap(entry["reason"] as? String)
            try await ctx.pressTwice(kind) { await model.commitCancel(reason: reason) }
        case "reopen":
            ctx.server.configure { $0.statusID = "st-canceled"; $0.statusName = "Canceled"; $0.statusCategory = "canceled" }
            let model = StatusQuickPanelModel(session: ctx.session())
            await model.load()
            let reason = try XCTUnwrap(entry["reason"] as? String)
            try await ctx.pressTwice(kind) { await model.commitReopen(reason: reason) }
        case "priority":
            let model = PriorityQuickPanelModel(session: ctx.session())
            await model.load()
            let priority = try XCTUnwrap(entry["priority"] as? String)
            try await ctx.pressTwice(kind) { await model.commitPriority(priority) }
        case "tags":
            let model = TagsQuickPanelModel(session: ctx.session())
            await model.load()
            for id in try XCTUnwrap(entry["tag_ids"] as? [String]) { model.setSelected(tagID: id, on: true) }
            try await ctx.pressTwice(kind) { await model.commitTags() }
        default:
            return false
        }
        return true
    }

    private func runAssignOrEpicCase(_ kind: String, entry: [String: Any], ctx: CaseRunnerContext) async throws -> Bool {
        switch kind {
        case "assign_me":
            let model = AssigneeQuickPanelModel(session: ctx.session())
            await model.load()
            try await ctx.pressTwice(kind) { await model.commitDirectAssignMe() }
        case "assign_worker":
            let model = AssigneeQuickPanelModel(session: ctx.session())
            await model.load()
            XCTAssertTrue(model.selectWorker(id: try XCTUnwrap(entry["session_id"] as? String)))
            model.reason = try XCTUnwrap(entry["reason"] as? String)
            try await ctx.pressTwice(kind) { await model.commitSelection() }
        case "assign_unassigned":
            ctx.server.configure { $0.plannedAssignee = ["kind": "human"] }
            let model = AssigneeQuickPanelModel(session: ctx.session())
            await model.load()
            model.selectUnassigned()
            model.reason = try XCTUnwrap(entry["reason"] as? String)
            try await ctx.pressTwice(kind) { await model.commitSelection() }
        case "epic_move":
            let model = PrimaryEpicQuickPanelModel(session: ctx.session())
            await model.load()
            await model.prepareMove(to: try XCTUnwrap(entry["to_epic_id"] as? String))
            try await ctx.pressTwice(kind) { await model.confirmMove() }
        default:
            return false
        }
        return true
    }

    private func runArchiveUndoOrCaptureCase(_ kind: String, entry: [String: Any], ctx: CaseRunnerContext) async throws -> Bool {
        switch kind {
        case "archive_preview": try await ctx.runArchivePreview()
        case "archive": try await ctx.runArchiveKeep()
        case "unarchive": try await ctx.runUnarchive(reason: try XCTUnwrap(entry["reason"] as? String))
        case "undo_status":
            let model = StatusQuickPanelModel(session: ctx.session())
            await model.load()
            ctx.fixture.device.permit(2)
            assertTrue(await model.commitStatus(id: "st-blocked"))
            try await ctx.runUndo()
        case "undo_archive":
            try await ctx.runArchiveKeep()
            ctx.fixture.device.permit()
            try await ctx.runUndo()
        case "capture_bug", "capture_playtest":
            let expected = try XCTUnwrap(entry["expected_fields"] as? [String: Any])
            let starters = try XCTUnwrap(expected["starter_fields"] as? [String: String])
            let title = kind == "capture_bug" ? "Bug" : "Playtest"
            let keys = kind == "capture_bug" ? ["reproduction", "expected", "actual"] : ["build", "platform", "clip"]
            try await ctx.runCaptureKind(kindTitle: title, keys: keys, values: starters)
        default:
            return false
        }
        return true
    }

    private func verifyRefusal(_ entry: [String: Any], ctx: CaseRunnerContext) async throws {
        let kind = try XCTUnwrap(entry["kind"] as? String)
        let before = ctx.fixture.requests("/v1/command-admissions").count
        ctx.reset()
        switch kind {
        case "readiness_empty_brief":
            ctx.server.configure { $0.brief = "   " }
            let model = StatusQuickPanelModel(session: ctx.session())
            await model.load()
            assertFalse(await model.commitReadiness(ready: true))
        case "cancel":
            let model = StatusQuickPanelModel(session: ctx.session())
            await model.load()
            assertFalse(await model.commitCancel(reason: entry["reason"] as? String ?? ""))
        case "reopen":
            ctx.server.configure { $0.statusID = "st-canceled"; $0.statusName = "Canceled"; $0.statusCategory = "canceled" }
            let model = StatusQuickPanelModel(session: ctx.session())
            await model.load()
            assertFalse(await model.commitReopen(reason: entry["reason"] as? String ?? ""))
        case "assign_worker_no_reason":
            let model = AssigneeQuickPanelModel(session: ctx.session())
            await model.load()
            XCTAssertTrue(model.selectWorker(id: try XCTUnwrap(entry["session_id"] as? String)))
            model.reason = ""
            assertFalse(await model.commitSelection())
        case "trash":
            ctx.server.configure { $0.trashed = true }
            let model = PriorityQuickPanelModel(session: ctx.session())
            await model.load()
            assertFalse(await model.commitPriority("high"))
        case "stale":
            ctx.server.configure { $0.revision = 6 }
            let model = PriorityQuickPanelModel(session: ctx.session())
            await model.load()
            assertFalse(await model.commitPriority("high"))
        default:
            XCTFail("Unhandled edit-cases.json refusal kind: \(kind)")
        }
        XCTAssertEqual(ctx.fixture.requests("/v1/command-admissions").count, before, "Refusal \(kind) must admit 0 commands")
    }
}
