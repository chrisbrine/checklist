import AppKit
import SwiftUI
import XCTest
@testable import ChecklistApp
@testable import ChecklistWatchCore

@MainActor
final class TicketLinkedDetailTests: XCTestCase {
    func testOnlyProjectAndEvidenceLinksNeedSeparatePresentation() throws {
        let id = WatchID("p", "item")
        XCTAssertTrue(TicketLinkedDetail.handles(.project(id)))
        let target = try XCTUnwrap(EvidenceTarget(.object(["id": .string("file"), "revision": .integer(1)]), ticket: id))
        XCTAssertTrue(TicketLinkedDetail.handles(.evidence(target)))
        for destination: WatchDestination in [.ticket(id), .triage(id), .epic(id), .batch(id)] {
            XCTAssertFalse(TicketLinkedDetail.handles(destination))
        }
        XCTAssertFalse(TicketLinkedDetail.handles(nil))
    }

    func testWorkspaceRetainsDirectLinksWithoutParallelListOrDetailReads() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            guard request.path == "/v1/projects" else { return false }
            WatchFixture.projects(reply)
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        model.suppressListingReads = true
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let project = WatchID("p", "p")
        let ticket = WatchID("p", "original")
        model.selectProject(project)
        model.open(.ticket(ticket))
        await model.action?.value
        model.open(.project(project))
        model.refresh()
        await model.action?.value
        XCTAssertFalse(model.projects.isLoading)
        model.back()
        await model.action?.value
        XCTAssertEqual(model.navigation.current?.destination, .ticket(ticket))
        let adapter = WatchTicketWindow(watcher: model)
        XCTAssertEqual(adapter.opened.last?.id.rawValue, ticket.id)
        XCTAssertEqual(adapter.query.project?.rawValue, project.project)
        XCTAssertFalse(fixture.server.requests.contains {
            $0.path.contains("/tickets") || $0.path.contains("/epics") || $0.path.hasSuffix("/settings")
        })
    }

    func testKeyboardBackAndCloseRestoreOpeningFocus() async throws {
        let model = WatchModel()
        let original = WatchDestination.project(.init("p", "p"))
        let related = WatchDestination.project(.init("q", "q"))
        _ = NSApplication.shared
        let host = NSHostingView(rootView: TicketLinkedDetail(model: model))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 650),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        model.open(original)
        model.open(related)
        try await Task.sleep(for: .milliseconds(80))
        host.layoutSubtreeIfNeeded()

        try sendKey("[", keyCode: 33, modifiers: .command, to: window)
        XCTAssertEqual(model.navigation.current?.destination, original)
        XCTAssertEqual(model.navigation.focus, .row(related))
        try await Task.sleep(for: .milliseconds(80))
        try sendKey("\u{1b}", keyCode: 53, modifiers: [], to: window)
        XCTAssertNil(model.navigation.current)
        XCTAssertEqual(model.navigation.focus, .row(original))
    }

    private func sendKey(_ characters: String, keyCode: UInt16, modifiers: NSEvent.ModifierFlags,
                         to window: NSWindow) throws {
        let event = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
            timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil,
            characters: characters, charactersIgnoringModifiers: characters, isARepeat: false, keyCode: keyCode))
        if window.contentView?.performKeyEquivalent(with: event) != true { window.sendEvent(event) }
    }
}
