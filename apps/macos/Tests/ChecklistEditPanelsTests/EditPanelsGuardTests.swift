import AppKit
import ChecklistEditPanels
import ChecklistTicketIntents
import ChecklistTransport
import SwiftUI
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTrustedControls

/// Proves 400 ms settle (399 ms refused), double-click refusal, guarded `DecisionButton` enforcement
/// on page-opened quick panels, and zero WebKit / `ChecklistSharedWeb` / `ChecklistSharedTickets` imports.
@MainActor
final class EditPanelsGuardTests: XCTestCase {
    func testSettleRefuses399MsAndAccepts400MsAfterAllKeysReleased() {
        var input = StripInput()
        input.reset(held: true)
        input.presented(at: 10.0, held: true)
        XCTAssertFalse(input.resting(at: 10.500), "Held key or button must prevent settle from starting")

        input.presented(at: 10.1, held: false)
        XCTAssertFalse(input.resting(at: 10.499), "399 ms after settle onset must still be refused")
        XCTAssertFalse(
            input.begin(.init(source: .mouse, control: "quick-readiness", onset: 10.499),
                        trusted: true, focused: true, single: true),
            "Press at 399 ms must be refused"
        )

        XCTAssertTrue(input.resting(at: 10.500), "400 ms after settle onset must be resting")
        XCTAssertTrue(
            input.begin(.init(source: .mouse, control: "quick-readiness", onset: 10.500),
                        trusted: true, focused: true, single: true),
            "Trusted single press at 400 ms must begin"
        )
        XCTAssertTrue(input.consume(.mouse, control: "quick-readiness", now: 10.550))
        XCTAssertFalse(input.consume(.mouse, control: "quick-readiness", now: 10.560),
                       "Consumed press cannot replay")
    }

    func testDoubleClickIsRefusedWithinIntervalAndProximity() {
        var history = ClickHistory()
        let origin = CGPoint(x: 120, y: 80)

        XCTAssertTrue(history.single(at: origin, time: 1.0, count: 1, interval: 0.5))
        XCTAssertFalse(history.single(at: origin, time: 1.2, count: 2, interval: 0.5),
                       "AppKit clickCount == 2 must be refused")
        XCTAssertFalse(history.single(at: CGPoint(x: 124, y: 83), time: 1.4, count: 1, interval: 0.5),
                       "Second click within doubleClickInterval and <= 8 px must be refused")
        XCTAssertTrue(history.single(at: CGPoint(x: 160, y: 80), time: 1.5, count: 1, interval: 0.5),
                      "Distinct click > 8 px away is a fresh single click")
        XCTAssertTrue(history.single(at: CGPoint(x: 160, y: 80), time: 2.2, count: 1, interval: 0.5),
                      "Click after doubleClickInterval elapses is a fresh single click")
    }

    func testPriorityQuickPanelRendersGuardedDecisionButtonsAndRejectsPrematureSyntheticPress() async throws {
        let server = EditTestServer()
        let displayed = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("5"))

        try await server.withPermittedSession { fixture, _ in
            let provider = EditFormProvider(client: fixture.client)
            let intent = TicketIntent.ticketChange(.init(
                target: displayed, what: .priority, anchor: TicketAnchor(x: 10, y: 20, width: 80, height: 28)
            ))
            let (view, gate) = try hostGuardedForm(provider: provider, intent: intent, size: CGSize(width: 440, height: 360))
            defer { view.close() }

            try await view.wait("priority buttons loaded") { !view.views(DecisionButton.self).isEmpty }
            let highButton = try XCTUnwrap(view.views(DecisionButton.self).first { $0.key == "quick-priority-high" })
            try await view.wait("high button enabled") { highButton.isEnabled }

            // Synthetic performClick and unsettled accessibility press (< 400 ms) must produce zero admissions.
            highButton.performClick(nil)
            XCTAssertFalse(highButton.accessibilityPerformPress())
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 0)
            XCTAssertEqual(server.signatures.values.count, 0)

            // Focus and wait past 400 ms settle: explicit accessible press commits exactly once.
            gate.focus("quick-priority-high")
            try await Task.sleep(for: .milliseconds(550))
            XCTAssertTrue(highButton.accessibilityPerformPress())
            try await view.wait("priority command committed") {
                fixture.requests("/v1/commands/task_edit").count == 1
            }
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
        }
    }

    func testKeptDraftAssigneeUpgradeUsesGuardedDecisionButtons() async throws {
        let server = EditTestServer()
        let displayed = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("5"))

        try await server.withPermittedSession { fixture, receipts in
            try await fixture.client.saveDraft(
                try makeSavedAssignmentDraftData(),
                target: DraftScope(projectID: "p", form: "ticket-assignment:t1")
            )
            server.configure { $0.failNextCommandWith503 = true }
            let seed = PriorityQuickPanelModel(session: EditPanelSession(
                client: fixture.client, displayed: displayed, receipts: TicketEditReceiptStore()
            ))
            await seed.load()
            assertFalse(await seed.commitPriority("high"))
            server.configure { $0.revision = 5 }

            let admissionsBefore = fixture.requests("/v1/command-admissions").count
            let provider = EditFormProvider(client: fixture.client, receipts: receipts)
            let intent = TicketIntent.ticketChange(.init(
                target: displayed, what: .assignee, anchor: TicketAnchor(x: 10, y: 20, width: 80, height: 28)
            ))
            let (view, _) = try hostGuardedForm(provider: provider, intent: intent, size: CGSize(width: 540, height: 520))
            defer { view.close() }

            try await view.wait("kept-draft sheet guarded buttons") {
                let keys = Set(view.views(DecisionButton.self).map(\.key))
                return keys.contains("save-assignment") && keys.contains("check-pending")
            }
            let checkButton = try XCTUnwrap(view.views(DecisionButton.self).first { $0.key == "check-pending" })
            checkButton.performClick(nil)
            XCTAssertFalse(checkButton.accessibilityPerformPress())
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, admissionsBefore)
        }
    }

    func testKeptDraftAssigneeUpgradeRefusesStaleAndTrashedTickets() async throws {
        let server = EditTestServer()
        let fixture = try server.makeFixture()
        let displayed = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("5"))

        try await fixture.withSession { _ in
            try await fixture.client.saveDraft(
                try makeSavedAssignmentDraftData(),
                target: DraftScope(projectID: "p", form: "ticket-assignment:t1")
            )
            let receipts = TicketEditReceiptStore()

            // Stale displayed revision (rev 6 vs displayed rev 5) MUST refuse the kept-draft sheet upgrade.
            server.configure { $0.revision = 6 }
            let staleModel = AssigneeQuickPanelModel(session: EditPanelSession(
                client: fixture.client, displayed: displayed, receipts: receipts
            ))
            await staleModel.load()
            XCTAssertTrue(staleModel.hasKeptDraft)
            XCTAssertNotNil(staleModel.session.staleMessage)
            XCTAssertFalse(staleModel.shouldUpgradeToKeptDraftSheet)

            // Trashed ticket MUST also refuse the kept-draft sheet upgrade (Row 88).
            server.configure { $0.revision = 5; $0.trashed = true }
            let trashModel = AssigneeQuickPanelModel(session: EditPanelSession(
                client: fixture.client, displayed: displayed, receipts: receipts
            ))
            await trashModel.load()
            XCTAssertFalse(trashModel.shouldUpgradeToKeptDraftSheet)
        }
    }

    private func hostGuardedForm(
        provider: EditFormProvider,
        intent: TicketIntent,
        size: CGSize
    ) throws -> (HostedView, StripGuard) {
        let form = try XCTUnwrap(provider.form(for: intent, entry: .page, close: {}))
        let gate = StripGuard(visible: { _ in true })
        gate.scrolls = true
        gate.current = { true }
        let view = HostedView(form.environment(\.commitGuard, gate).background(StripSurface(gate: gate)), size: size)
        return (view, gate)
    }

    func testChecklistEditPanelsImportsZeroWebKitOrSharedWebModules() throws {
        let root = URL(filePath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let folder = root.appending(path: "Sources/ChecklistEditPanels")
        let files = try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "swift" }
        XCTAssertGreaterThanOrEqual(files.count, 8, "Expected full ChecklistEditPanels Swift module")
        let forbidden: Set<String> = ["WebKit", "ChecklistSharedWeb", "ChecklistSharedTickets"]
        let pattern = #/(?m)^\s*(?:@[A-Za-z_]+(?:\([^)]*\))?\s+)*(?:(?:package|public|internal|private|fileprivate)\s+)?import\s+([A-Za-z_]+)/#

        for file in files {
            let text = try String(contentsOf: file, encoding: .utf8)
            let imported = Set(text.matches(of: pattern).map { String($0.output.1) })
            XCTAssertEqual(imported.intersection(forbidden), [], file.lastPathComponent)
            XCTAssertFalse(text.contains("@testable"), file.lastPathComponent)
            XCTAssertFalse(text.contains("@_exported"), file.lastPathComponent)
        }
    }
}
