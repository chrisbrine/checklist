import AppKit
import SwiftUI
import XCTest
import ChecklistTestViews
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
@testable import ChecklistTrustedControls

@MainActor
final class AnswerKeyboardTests: XCTestCase {
    private func form(_ type: String = "text", prompt: String = "When?") throws -> OwnerRequest {
        var row = requestRow(withReview: false)
        var question: [String: Any] = ["type": type, "id": "q", "prompt": prompt]
        if type == "choice" {
            question["allow_custom"] = true
            question["options"] = [["id": "a", "label": "Cancel request"], ["id": "b", "label": "Later"]]
        }
        row["questions"] = [question]
        row["file_requests"] = []
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        return try OwnerRequest(entry: entry, request: wire(row), review: .null)
    }

    private func event(_ host: HostedView) throws -> NSEvent {
        let button = try XCTUnwrap(host.views(DecisionButton.self).first)
        return try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .command, timestamp: 10,
                                               windowNumber: button.window?.windowNumber ?? 0, context: nil,
                                               characters: "\r", charactersIgnoringModifiers: "\r", isARepeat: false, keyCode: 36))
    }

    func testCommandReturnAndSpokenMeaningInEachMode() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let text = try form()
            let desk = RequestDesk.of(fixture.client, RequestTarget(text.entry))
            try await desk.install(text, for: scope)
            let session = AnswerSession(desk: desk)
            let host = HostedView(AnswerStrip(session: session))
            defer { host.close() }
            let before = fixture.device.signaturesProduced
            let page = NativeDraftSource()
            XCTAssertFalse(desk.edit("q", .string("page"), from: page.next(), seen: 0).accepted)
            XCTAssertFalse(desk.edit("explanation", .string("page"), from: page.next(), seen: 0).accepted)
            XCTAssertTrue(desk.draft.isEmpty)
            try await focus(session, host, key: "title")
            session.binding("q".opaqueID).wrappedValue = "Friday"
            try await focus(session, host, key: "send")
            session.binding(RequestDraft.note).wrappedValue = "Here is why"
            for mode in [AnswerMode.ask, .cannot, .part, .cancel] {
                session.mode = mode
                try await focus(session, host, key: mode == .part || mode == .cancel ? "title" : "send")
            }
            try await options(session, host, scope)
            XCTAssertEqual(fixture.device.signaturesProduced, before)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            try await desk.flush()
        }
    }

    private func options(_ session: AnswerSession, _ host: HostedView, _ scope: InstallationScope) async throws {
        let desk = session.desk
        session.mode = .answer
        try await desk.install(form("choice"), for: scope)
        try await focus(session, host, key: "title")
        session.mode = .own
        try await focus(session, host, key: "send")
        try await desk.install(form("check"), for: scope)
        session.mode = .unchecked
        try await focus(session, host, key: "send")
        session.mode = .answer
        desk.sending = true
        try await focus(session, host, key: "title")
        desk.sending = false
        desk.result = .pending("unknown")
        try await focus(session, host, key: "title")
        desk.result = nil
        desk.invalidate()
        try await focus(session, host, key: "title")
    }

    private func focus(_ session: AnswerSession, _ host: HostedView, key: String) async throws {
        try await Task.sleep(for: .milliseconds(75))
        _ = try host.image()
        let event = try event(host)
        XCTAssertTrue(session.gate.handleKey(event))
        let focused = try XCTUnwrap(host.views(DecisionButton.self).first { $0.window?.firstResponder === $0 })
        XCTAssertEqual(focused.key, key, "\(session.mode) · \(session.gate.focusedKey ?? "nil")")
        XCTAssertTrue(focused.accessibilityLabel()?.contains("Fixture project") == true)
        XCTAssertFalse(focused.accessibilityPerformPress(), "Focus movement cannot supply the next press")
        XCTAssertFalse(session.desk.sending && key == "send")
    }

    func testAXPressRequiresRealHitAndSettlingAndCannotBeBorrowedByAnotherOption() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let request = try form("choice")
            let desk = RequestDesk.of(fixture.client, RequestTarget(request.entry))
            try await desk.install(request, for: scope)
            let gate = StripGuard(visible: { _ in true })
            let session = AnswerSession(desk: desk, gate: gate)
            let host = HostedView(AnswerStrip(session: session))
            defer { host.close() }
            try await Task.sleep(for: .milliseconds(120))
            let buttons = host.views(DecisionButton.self)
            let choice = try XCTUnwrap(buttons.first { $0.key == "1" })
            XCTAssertEqual(choice.title, "1 “Cancel request”")
            XCTAssertTrue(choice.hit)
            choice.performClick(nil)
            XCTAssertFalse(desk.sending)
            XCTAssertFalse(choice.accessibilityPerformPress())
            XCTAssertFalse(choice.accessibilityPerformPress())
            try await Task.sleep(for: .milliseconds(550))
            let cover = NSView(frame: choice.frame)
            choice.superview?.addSubview(cover)
            XCTAssertFalse(choice.hit)
            XCTAssertFalse(choice.accessibilityPerformPress())
            cover.removeFromSuperview()
            XCTAssertFalse(choice.accessibilityPerformPress())
            try await Task.sleep(for: .milliseconds(550))
            XCTAssertTrue(gate.sample(), "Current \(gate.current()) focus \(gate.focusedKey ?? "none") \(buttons.map { $0.key + String($0.hit) })")
            XCTAssertTrue(choice.accessibilityPerformPress())
            XCTAssertTrue(desk.sending)
            XCTAssertFalse(choice.accessibilityPerformPress())
            desk.invalidate()
            try await Task.sleep(for: .milliseconds(100))
            XCTAssertTrue(fixture.requests("/v1/commands/human_request_answer").isEmpty)
        }
    }

    func testMoreTextLabelsAndFinalByteInBinding() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let prefix = String(repeating: "a", count: 3999)
            let desk = RequestDesk.of(fixture.client, RequestTarget(try form().entry))
            let session = AnswerSession(desk: desk)
            try await desk.install(form(prompt: prefix + "Q"), for: scope)
            XCTAssertEqual(try layout(session).more, "More question text")
            try await desk.install(form(), for: scope)
            session.binding("q".opaqueID).wrappedValue = prefix + "B"
            let first = try desk.plan(.answer)
            XCTAssertEqual(try layout(session).more, "More answer text")
            session.binding("q".opaqueID).wrappedValue = prefix + "C"
            let last = try desk.plan(.answer)
            XCTAssertNotEqual(first.action.intent.arguments, last.action.intent.arguments)
            XCTAssertThrowsError(try desk.reserve(first))
            session.binding("q".opaqueID).wrappedValue = "yes"
            session.binding(RequestDraft.note).wrappedValue = prefix + "D"
            XCTAssertEqual(try layout(session).more, "More note text")
            try await desk.flush()
        }
    }

    private func layout(_ session: AnswerSession) throws -> AnswerLayout {
        let scene = try AnswerScene(session, XCTUnwrap(session.desk.request))
        let page = CGSize(width: 900, height: 598)
        let layout = AnswerLayout(scene, size: page, scale: 1.8, open: false, draft: session.desk.draft)
        XCTAssertTrue(layout.opener)
        XCTAssertEqual(scene.destination(opener: layout.opener), "title")
        return layout
    }
}
