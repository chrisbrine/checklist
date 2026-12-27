import AppKit
import ChecklistGroupPanels
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTrustedControls
import SwiftUI
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTransport

/// Security & border proofs for CL-864 T6 (`ChecklistGroupPanels`):
/// 1. Opening every group & bulk form, switching kinds, and reloading produce ZERO admissions/signatures/journal/pasteboard writes.
/// 2. Page-opened `CommitButton` controls reject premature synthetic clicks/accessibility presses before 400 ms settle.
/// 3. `ChecklistGroupPanels` imports zero WebKit, `ChecklistSharedWeb`, or `ChecklistSharedTickets`.
@MainActor
final class GroupPanelsZeroSignatureTests: XCTestCase {
    func testEveryGroupAndBulkIntentSignsNothingOnOpenChooseOrReload() async throws {
        let signatures = Record<Int>()
        let fixture = try makeReadOnlyFixture(signatures: signatures)
        let pasteboardBefore = NSPasteboard.general.changeCount

        try await fixture.withSession { _ in
            let admissionsBefore = fixture.requests("/v1/command-admissions").count
            let commandsBefore = commandRequests(in: fixture)
            let journalBefore = try await fixture.client.pendingCommandIDs().count

            let provider = GroupFormProvider(client: fixture.client)
            XCTAssertEqual(provider.forms, [.groupForm, .bulkForm])

            // Mount every Epic & Triage form intent and every Bulk change intent twice (initial + reload).
            for intent in allSupportedIntents() {
                try await hostIntent(intent, provider: provider)
                try await hostIntent(intent, provider: provider)
            }

            XCTAssertEqual(fixture.requests("/v1/command-admissions").count - admissionsBefore, 0, "Zero admissions on open/reload")
            XCTAssertEqual(commandRequests(in: fixture) - commandsBefore, 0, "Zero signed commands on open/reload")
            XCTAssertEqual(signatures.values.count, 0, "Zero owner signatures on open/reload")
            let journalAfter = try await fixture.client.pendingCommandIDs().count
            XCTAssertEqual(journalAfter - journalBefore, 0, "Zero journal entries")
            XCTAssertEqual(NSPasteboard.general.changeCount, pasteboardBefore, "Zero pasteboard writes on open/reload")
        }
    }

    func testPageEntryBulkAndGroupSheetsWrapDecisionButtonAndRejectPrematurePress() async throws {
        let signatures = Record<Int>()
        let fixture = try makeReadOnlyFixture(signatures: signatures)

        try await fixture.withSession { _ in
            let provider = GroupFormProvider(client: fixture.client)
            let bulkIntent = TicketIntent.bulkForm(.init(
                project: TicketID("p"), change: .status,
                targets: [DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("5"))]
            ))
            let view = try XCTUnwrap(provider.form(for: bulkIntent, entry: .page, close: {}))
            let hosted = HostedView(view, size: CGSize(width: 600, height: 520))
            defer { hosted.close() }
            try await Task.sleep(for: .milliseconds(250))

            let decisionButtons = hosted.views(DecisionButton.self)
            XCTAssertFalse(decisionButtons.isEmpty, "Page-opened bulk sheet must guard Preview with DecisionButton")
            for button in decisionButtons {
                button.performClick(nil)
                _ = button.accessibilityPerformPress()
            }
            try await Task.sleep(for: .milliseconds(150))
            XCTAssertEqual(signatures.values.count, 0, "Premature synthetic press must not trigger any signature")
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 0)
        }
    }

    func testChecklistGroupPanelsImportsZeroWebKitOrSharedWebModules() throws {
        let root = URL(filePath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let dir = root.appending(path: "Sources/ChecklistGroupPanels")
        let files = try FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "swift" }
        XCTAssertFalse(files.isEmpty)
        let forbidden = ["import WebKit", "import ChecklistSharedWeb", "import ChecklistSharedTickets", "@testable", "@_exported"]
        for file in files {
            let text = try String(contentsOf: file, encoding: .utf8)
            for token in forbidden {
                XCTAssertFalse(text.contains(token), "\(file.lastPathComponent) must never contain \(token)")
            }
        }
    }

    private func hostIntent(_ intent: TicketIntent, provider: GroupFormProvider) async throws {
        let view = try XCTUnwrap(provider.form(for: intent, entry: .page, close: {}))
        let hosted = HostedView(view, size: CGSize(width: 580, height: 480))
        try await Task.sleep(for: .milliseconds(80))
        hosted.close()
    }

    private func commandRequests(in fixture: OwnerFixture) -> Int {
        fixture.server.requests.filter { $0.path.hasPrefix("/v1/commands/") }.count
    }

    private func allSupportedIntents() -> [TicketIntent] {
        let p = TicketID("p")
        let epicForms: [GroupEditForm] = [.new, .edit, .archive, .moveIn, .moveOut]
        let triageForms: [GroupEditForm] = [.new, .edit, .archive, .members, .status, .orchestrate, .finish]
        let target = [DisplayedRevision(project: p, id: TicketID("t1"), revision: TicketID("5"))]
        var intents: [TicketIntent] = []
        for form in epicForms {
            intents.append(.groupForm(.init(
                project: p, group: .epic,
                groupID: form == .new ? nil : TicketID("e1"),
                revision: form == .new ? nil : TicketID("2"),
                form: form
            )))
        }
        for form in triageForms {
            intents.append(.groupForm(.init(
                project: p, group: .triage,
                groupID: form == .new ? nil : TicketID("g1"),
                revision: form == .new ? nil : TicketID("4"),
                form: form
            )))
        }
        for change in BulkChangeKind.allCases {
            let items = (change == .undo || change == .recover) ? [] : target
            intents.append(.bulkForm(.init(project: p, change: change, targets: items)))
        }
        return intents
    }

    private func makeReadOnlyFixture(signatures: Record<Int>) throws -> OwnerFixture {
        try OwnerFixture(onPresence: { signatures.add(1) }) { request, reply, _ in
            if request.path == "/v1/projects/p/settings" {
                OwnerFixture.respond(reply, data: ["id": "p", "name": "Demo Project", "archived": false])
                return true
            }
            if request.path == "/v1/projects/p/epics" {
                OwnerFixture.respond(reply, data: ["groups": [Self.sampleEpicRow()]])
                return true
            }
            if request.path == "/v1/projects/p/triages" {
                OwnerFixture.respond(reply, data: ["groups": [Self.sampleTriageRow()]])
                return true
            }
            if request.path == "/v1/projects/p/taxonomy" {
                OwnerFixture.respond(reply, data: ["statuses": [["id": "st-q", "name": "Queued", "category": "queued"]], "tags": []])
                return true
            }
            if request.path == "/v1/projects/p/tickets" {
                OwnerFixture.respond(reply, data: ["tasks": [["id": "t1", "project_id": "p", "key": "CL-1", "title": "First", "revision": 5]], "has_more": false])
                return true
            }
            if request.path == "/v1/agents" {
                OwnerFixture.respond(reply, data: ["sessions": []])
                return true
            }
            return false
        }
    }

    nonisolated private static func sampleEpicRow() -> [String: Any] {
        ["id": "e1", "project_id": "p", "kind": "epic", "key": "CL-E1", "name": "Epic One",
         "description": "Brief", "archived": false, "revision": 2, "task_ids": ["t1"]]
    }

    nonisolated private static func sampleTriageRow() -> [String: Any] {
        ["id": "g1", "project_id": "p", "kind": "triage", "key": "CL-T1", "name": "Triage One",
         "purpose": "Purpose", "archived": false, "revision": 4, "plan": false,
         "task_ids": ["t1"], "members": [["task_id": "t1", "joined_at": "2026-12-26T16:00:00Z"]],
         "orchestration_connection": "current",
         "orchestration": ["id": "orch-1", "state": "active", "session_id": "sess-1", "provider": "claude",
                           "session_authorization_generation": "1", "progress": "Running"],
         "orchestrator": ["orchestration_id": "orch-1", "session_id": "sess-1", "provider": "claude"]]
    }
}
