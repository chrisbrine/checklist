import AppKit
import SwiftUI
import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistOwner
@testable import ChecklistSharedNeedsYou
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

/// CL-1023 (W4): a late `didSend` reply must ask the strip that stands there now (`self.session?.isTyping`),
/// not the detached `AnswerSession` that was replaced after navigating away and back to the same `RequestDesk`.
@MainActor
final class LateReplySessionTests: XCTestCase {
    private let first = NeedsYouRequest(project: PageID("p"), id: PageID("request-1"))
    private let second = NeedsYouRequest(project: PageID("p"), id: PageID("request-2"))
    private let versions = NeedsYouVersions(revision: "11", form: "7")

    func testLateDidSendAsksCurrentSessionWhetherOwnerIsTyping() async throws {
        let fixture = try makeFixture()
        let name = "org.checklist.test.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }

        try await fixture.withSession { _ in
            let links = NeedsYouBridge.Links(ticket: { _ in }, project: { _ in }, sheet: { _ in })
            let bridge = NeedsYouBridge(fixture.client, visit: NeedsYouVisit(window: nil, defaults: defaults), links: links)
            bridge.keep([first.project])

            // 1. Open request 1 -> original sessionA.
            try await bridge.select(first, at: versions)
            let oldSession = try XCTUnwrap(bridge.session)

            // 2. Navigate to request 2, then back to request 1 -> new sessionB on the SAME RequestDesk.
            try await bridge.select(second, at: versions)
            try await bridge.select(first, at: versions)
            let currentSession = try XCTUnwrap(bridge.session)
            XCTAssertTrue(oldSession !== currentSession, "Returning to request 1 creates a new AnswerSession")
            XCTAssertTrue(oldSession.desk === currentSession.desk, "Both sessions share the same RequestDesk")

            // 3. Mount ONLY the current strip in a window where the owner is typing in a native text field.
            let (window, field) = makeWindow(with: currentSession)
            defer { window.close() }
            XCTAssertTrue(window.makeFirstResponder(field))
            try await waitUntil("current strip observes typing") { currentSession.isTyping }
            XCTAssertFalse(oldSession.isTyping, "Detached earlier session has no window surface")

            // 4. Late reply arrives on oldSession: must ask currentSession.isTyping -> isQuiet == true.
            let beforeCount = bridge.commands.waiting.count
            oldSession.didSend(true)
            let queued = Array(bridge.commands.waiting.dropFirst(beforeCount))
            XCTAssertEqual(queued.count, 1)
            XCTAssertEqual(queued.first?.call, .move)
            XCTAssertEqual(queued.first?.json, "1")
            XCTAssertEqual(queued.first?.isQuiet, true, "Must check current session.isTyping so keyboard stays in the field")

            // 5. When nobody is typing, the same late reply moves non-quietly.
            window.makeFirstResponder(nil)
            XCTAssertFalse(currentSession.isTyping)
            let quietCount = bridge.commands.waiting.count
            oldSession.didSend(true)
            let activeQueued = Array(bridge.commands.waiting.dropFirst(quietCount))
            XCTAssertEqual(activeQueued.count, 1)
            XCTAssertEqual(activeQueued.first?.isQuiet, false)

            // 6. When the owner is on another request (different desk), oldSession.didSend does nothing.
            try await bridge.select(second, at: versions)
            let otherCount = bridge.commands.waiting.count
            oldSession.didSend(true)
            XCTAssertEqual(bridge.commands.waiting.count, otherCount)
        }
    }

    private func makeWindow(with session: AnswerSession) -> (NSWindow, NSTextField) {
        _ = NSApplication.shared
        let container = NSView(frame: NSRect(x: 0, y: 0, width: 700, height: 280))
        let host = NSHostingView(rootView: AnswerStrip(session: session).frame(width: 700, height: 240))
        host.frame = NSRect(x: 0, y: 40, width: 700, height: 240)
        let field = NSTextField(frame: NSRect(x: 10, y: 8, width: 220, height: 24))
        container.addSubview(host)
        container.addSubview(field)
        let window = NSWindow(contentRect: container.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = container
        host.layoutSubtreeIfNeeded()
        return (window, field)
    }

    private func makeFixture() throws -> OwnerFixture {
        try OwnerFixture { request, reply, _ in
            let parts = request.path.split(separator: "/").map(String.init)
            guard parts.count == 5, parts[1] == "projects", parts[3] == "requests" else { return false }
            let row = requestRow(revision: 11, form: 7, withReview: false)
                .merging(["id": parts[4], "project_id": parts[2]]) { $1 }
            OwnerFixture.respond(reply, data: ["request": row])
            return true
        }
    }

    private func waitUntil(_ what: String, condition: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        while !condition() {
            guard ContinuousClock.now < deadline else { XCTFail("Timed out waiting for \(what)"); throw CancellationError() }
            try await Task.sleep(for: .milliseconds(15))
        }
    }
}
