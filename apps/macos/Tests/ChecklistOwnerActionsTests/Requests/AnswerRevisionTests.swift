import AppKit
import ChecklistStyle
import ChecklistTestViews
import SwiftUI
import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
@testable import ChecklistTrustedControls

@MainActor
final class AnswerRevisionTests: XCTestCase {
    typealias Field = [String: Any]
    private let principal = "3b0e5a4c-5f0e-4a7e-9f53-0d6a4b1c2d3e"
    private let project = "a3854aea-0000-4000-8000-40ce4a4f0cd6"
    private let choice: Field = ["id": "q", "type": "choice", "prompt": "Choose a release day", "allow_custom": true,
                                 "options": [["id": "a", "label": "Monday"], ["id": "b", "label": "Tuesday"]]]
    private let questions: [Field] = (1...3).map { ["id": "q\($0)", "type": "text", "prompt": "What did you see in room \($0)?"] }
    private let size = CGSize(width: 900, height: 598)

    private func row(_ fields: [Field]) -> Field {
        var row = requestRow(withReview: false)
        row["questions"] = fields
        row["file_requests"] = []
        row["requester"] = principal
        row["created_at"] = "2026-12-26T21:15:39.17265+00:00"
        return row
    }

    private func using(_ fields: [Field], saved: RequestDraft? = nil,
                       _ work: (AnswerSession, OwnerRequest, OwnerFixture) async throws -> Void) async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path.hasSuffix("/requests/request-1") else { return false }
            reply.json(404, ["error": ["code": "NOT_FOUND"]])
            return true
        }
        try await fixture.withSession { scope in
            var item = fixtureEntry("request", "request-1")
            item["requester_display"] = principal
            let form = try OwnerRequest(entry: InboxEntry(wire(item)), request: wire(row(fields)), review: .null)
            if let saved { try await fixture.client.saveDraft(JSONEncoder().encode(saved), target: form.draftScope) }
            let desk = RequestDesk.of(fixture.client, RequestTarget(form.entry))
            try await desk.install(form, for: scope)
            defer { desk.revoke() }
            try await work(AnswerSession(desk: desk), form, fixture)
        }
    }

    func testOwnFieldNeverSendsASavedChoice() async throws {
        let saved = RequestDraft(selections: ["q".opaqueID: ["b".opaqueID]])
        try await using([choice], saved: saved) { session, form, _ in
            session.mode = .own
            let scene = AnswerScene(session, form)
            XCTAssertNil(scene.plan)
            XCTAssertEqual(scene.destination(opener: false), "title")
            XCTAssertEqual(session.desk.draft.selections, saved.selections)
            session.binding("q".opaqueID).wrappedValue = " Friday "
            let line = try XCTUnwrap(AnswerScene(session, form).statement?.arguments["answers"].array.first)
            XCTAssertEqual(line["option_ids"], .array([]))
            XCTAssertEqual(line["custom_text"].string, "Friday")
            try await session.desk.flush()
        }
    }

    func testPlaceAndSpokenLabelsUseDisplayNamesOnly() async throws {
        try await using([choice]) { session, form, _ in
            let scene = AnswerScene(session, form)
            XCTAssertFalse(scene.spoken.contains(self.principal))
            XCTAssertEqual(form.place, "Fixture project · PX-1")
            XCTAssertFalse(scene.requester.contains(self.principal))
        }
        var linked = row([choice])
        linked["project_id"] = project
        let target = RequestTarget(project: project.opaqueID, request: "request-1".opaqueID)
        let entry = try target.entry(wire(linked))
        let form = try OwnerRequest(entry: entry, request: wire(linked), review: .null)
        for raw in [project, principal, "T21:15:39"] { XCTAssertFalse(form.place.contains(raw), form.place) }
    }

    func testEachWindowCanFinishItsText() async throws {
        try await using(questions) { session, _, _ in
            let desk = session.desk
            let a = NativeDraftSource(), b = NativeDraftSource()
            for text in ["a", "ab", "abc"] { _ = desk.edit("q1", .string(text), from: a.next(), seen: 0) }
            XCTAssertTrue(desk.edit("q1", .string("X"), from: b.next(), seen: 0).conflict)
            for n in 1...4 {
                let first = desk.edit("q1", .string("abc\(n)"), from: a.next(), seen: 3)
                XCTAssertTrue(first.accepted && first.conflict)
                XCTAssertTrue(desk.edit("q1", .string("X\(n)"), from: b.next(), seen: 0).accepted)
            }
            XCTAssertEqual(desk.draft.text["q1".opaqueID], "abc4")
            XCTAssertEqual(desk.projection.fields["q1".opaqueID]?.second, "X4")
            try await desk.flush()
            try await self.gallery(session, "conflict")
            try await self.large(session, "conflict")
        }
    }

    func testUnavailableRefreshKeepsUnsavedTextAndStopsSigning() async throws {
        try await using(questions) { session, _, fixture in
            try await self.fill(fixture.client)
            let desk = session.desk
            XCTAssertEqual(desk.edit("q1", .string("keep this"), from: NativeDraftSource().next(), seen: 0).state, .unsaved)
            let host = HostedView(AnswerStrip(session: session))
            defer { host.close() }
            do {
                try await desk.open()
                XCTFail("Expected an unavailable request")
            } catch let error as ClientError { XCTAssertTrue(error.isUnavailableProjection) }
            try await host.wait("the unavailable request") { host.shows("This request is no longer available.") }
            _ = try host.image()
            XCTAssertFalse(fixture.requests("/v1/projects/p/requests/request-1").isEmpty)
            XCTAssertEqual(desk.state, .unsaved)
            XCTAssertEqual(desk.draft.text["q1".opaqueID], "keep this")
            XCTAssertTrue(desk.problem?.contains("Not saved") == true)
            XCTAssertTrue(desk.projection.fields.isEmpty)
            XCTAssertThrowsError(try desk.plan(.partial))
        }
    }

    func testCommandAndFolderLeaveAllFourAnswersUsable() async throws {
        let field: Field = ["id": "q", "type": "check", "prompt": "Does the build pass?",
                            "command": ["text": "swift test --filter Example", "working_directory": "/work/example"]]
        try await using([field]) { session, _, _ in
            try await self.show(session, "command") { host in
                self.assertFitsOrOpens(host)
                XCTAssertEqual(host.views(DecisionButton.self).filter { $0.title.hasPrefix("Copy") }.count, 2)
            }
            try await self.large(session, "command")
            session.expanded = true
            try await self.show(session, "command-open") { host in
                let choices = host.views(DecisionButton.self).filter { Int($0.key) != nil }
                XCTAssertEqual(Set(choices.map(\.title)), ["Pass", "Fail", "Decline", "Not checked"])
                XCTAssertTrue(choices.allSatisfy { $0.hit })
            }
        }
    }

    func testStatementWithAndWithoutStorageWarning() async throws {
        for full in [false, true] {
            try await using(questions) { session, _, fixture in
                if full { try await self.fill(fixture.client) }
                for n in 1...3 { session.binding("q\(n)".opaqueID).wrappedValue = "Room \(n) is ready" }
                if !full { try await session.desk.flush() }
                let name = full ? "warning" : "statement"
                try await self.show(session, name, check: self.assertFitsOrOpens)
                session.expanded = true
                try await self.show(session, name + "-open", check: self.assertReady)
                if full { try await self.large(session, "warning") }
            }
        }
    }

    private func assertReady(_ host: HostedView) {
        XCTAssertTrue(host.views(DecisionButton.self).contains { $0.key == "send" && $0.hit })
        assertFitsOrOpens(host)
    }

    private func assertFitsOrOpens(_ host: HostedView) {
        let buttons = host.views(DecisionButton.self)
        if buttons.contains(where: { $0.key == "open" && $0.hit }) { return }
        for scroll in host.views(NSScrollView.self) {
            let height = scroll.documentView?.bounds.height ?? 0
            XCTAssertLessThanOrEqual(height, scroll.contentView.bounds.height + 1)
        }
        let answers = buttons.filter { $0.key == "send" || Int($0.key) != nil }
        XCTAssertFalse(answers.isEmpty)
        XCTAssertTrue(answers.allSatisfy { $0.hit })
    }

    func testAllStripControlsScaleWithTheOptions() async throws {
        let approval: Field = ["id": "q", "type": "approval", "prompt": "Approve this release?"]
        try await using([approval]) { session, _, _ in
            try await self.show(session, "approval", scale: 1.8, check: self.assertScaled)
            session.note = true
            session.binding(RequestDraft.note).wrappedValue = "Keep the previous release available."
            try await session.desk.flush()
            try await self.gallery(session, "note")
        }
    }

    private func assertScaled(_ host: HostedView) {
        let buttons = host.views(DecisionButton.self)
        for name in ["Add a note", "Ask a question…", "⋯"] {
            let button = buttons.first { $0.title == name }
            XCTAssertEqual(button?.textScale, 1.8, name)
            XCTAssertEqual(button?.hit, true, name)
        }
    }

    func testSixteenUncertainActionsHaveAVisibleWayToReviewThem() async throws {
        try await using(questions) { session, _, fixture in
            let client = fixture.client
            let scope = try await client.currentScope()
            let action = try session.desk.plan(.snooze).action
            var journal = try await client.journal(scope)
            journal.commands = (1...16).map { _ in
                let admission = Admission(command_id: UUID().uuidString, command_admission: nil)
                return .init(admission: admission, intent: action.intent)
            }
            try await client.save(journal, scope: scope)
            try await self.show(session, "uncertain") { host in
                let buttons = host.views(DecisionButton.self)
                XCTAssertTrue(buttons.contains { $0.title == "Show them" && $0.hit })
                XCTAssertFalse(buttons.contains { $0.key == "send" && $0.isEnabled })
            }
        }
    }

    private func fill(_ client: ChecklistClient) async throws {
        for n in 0..<32 { try await client.saveDraft(Data([1]), target: DraftScope(projectID: "p", form: "draft-\(n)")) }
    }

    private func large(_ session: AnswerSession, _ name: String) async throws {
        guard ProcessInfo.processInfo.environment["CHECKLIST_STRIP_EVIDENCE"] != nil else { return }
        try await show(session, name + "-180", scale: 1.8) { host in
            if name == "command" {
                let copy = host.views(DecisionButton.self).filter { $0.title.hasPrefix("Copy") }
                XCTAssertEqual(copy.count, 2)
                XCTAssertTrue(copy.allSatisfy { $0.textScale == 1.8 })
            }
        }
    }

    private func gallery(_ session: AnswerSession, _ name: String) async throws {
        try await show(session, name) { _ in }
    }

    private func show(_ session: AnswerSession, _ name: String, scale: CGFloat = 1, check: (HostedView) -> Void) async throws {
        let folder = ProcessInfo.processInfo.environment["CHECKLIST_STRIP_EVIDENCE"]
        for mode in folder == nil ? [ColorScheme.light] : [.light, .dark] {
            let view = VStack(spacing: 0) {
                Color(nsColor: .underPageBackgroundColor)
                AnswerStrip(session: session)
            }.environment(\.checklistTextScale, scale).environment(\.colorScheme, mode)
            let host = HostedView(view, size: size, mode: mode)
            defer { host.close() }
            try await Task.sleep(for: .milliseconds(180))
            let image = try host.image()
            check(host)
            if let folder {
                let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])
                try XCTUnwrap(png).write(to: URL(fileURLWithPath: folder).appending(path: "\(name)-\(mode).png"))
            }
        }
    }
}
