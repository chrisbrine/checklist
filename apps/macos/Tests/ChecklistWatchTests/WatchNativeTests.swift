import AppKit
import SwiftUI
import XCTest
@testable import ChecklistApp

@MainActor
final class WatchNativeTests: XCTestCase {
    func testVisibleTicketTailRequestsNextPage() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets":
                let cursor = WatchFixture.args(request)["cursor"]
                let row = WatchFixture.record(cursor == nil ? "first" : "second", "p", "active")
                reply.json(WatchFixture.page(tasks: [row], cursors: .init(next: cursor == nil ? "more" : nil)))
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let task = try await fixture.start(model)
        defer { task.cancel() }
        XCTAssertEqual(model.tickets.value?.tasks.map(\.id.id), ["first"])

        _ = NSApplication.shared
        let bounds = NSRect(x: 0, y: 0, width: 900, height: 650)
        let window = NSWindow(contentRect: bounds, styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let host = NSHostingView(rootView: WatchView(model: model, connectionLabel: "Connected"))
        window.contentView = host
        host.layoutSubtreeIfNeeded()

        try await waitForWatch { model.tickets.value?.tasks.map(\.id.id) == ["first", "second"] }
        let cursors = fixture.server.requests.filter { $0.path == "/v1/tickets" }.compactMap {
            WatchFixture.args($0)["cursor"]
        }
        XCTAssertEqual(cursors, ["more"])
    }

    func testNativeLargeTextHostsListAndDetailAtBothContractSizes() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets":
                reply.json(WatchFixture.page(tasks: [WatchFixture.record("long", "p", "active",
                    title: "Review the tools and confirm each item in this release before it is handed off")], cursors: .init(next: "next")))
            case "/v1/projects/p/tickets/long":
                var ticket = WatchFixture.record("long", "p", "active", title: "Verify the exact shipped assets")
                ticket["brief"] = String(repeating: "Follow the linked checklist and record the original file’s digest. ", count: 16)
                reply.json(["data": ticket])
            case "/v1/projects/p/tickets/long/relations":
                reply.json(["data": ["relations": []]])
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let row = WatchDestination.ticket(.init("p", "long"))
        _ = NSApplication.shared

        for (width, height) in [(1100, 740), (900, 650)] {
            let host = NSHostingView(rootView: WatchView(model: model, connectionLabel: "Connected")
                .dynamicTypeSize(.accessibility2).frame(width: CGFloat(width), height: CGFloat(height)))
            let bounds = NSRect(x: 0, y: 0, width: width, height: height)
            let window = NSWindow(contentRect: bounds, styleMask: [.titled], backing: .buffered, defer: false)
            window.isReleasedWhenClosed = false
            defer { window.close() }
            window.contentView = host
            await Task.yield()
            try assertRendered(host, at: bounds)
            model.open(row)
            try await waitForWatch { model.detail.value?.primary.text("id") == "long" }
            await Task.yield()
            try assertRendered(host, at: bounds)
            model.close()
            XCTAssertEqual(model.navigation.focus, .row(row))
        }
    }

    func testKeyboardBackAndCloseRestoreOpeningFocus() async throws {
        let model = WatchModel()
        let original = WatchDestination.ticket(.init("p", "original"))
        let related = WatchDestination.ticket(.init("p", "related"))
        _ = NSApplication.shared
        let host = NSHostingView(rootView: WatchView(model: model, connectionLabel: "Connected"))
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

    private func assertRendered(_ host: NSView, at bounds: NSRect,
                                file: StaticString = #filePath, line: UInt = #line) throws {
        host.layoutSubtreeIfNeeded()
        XCTAssertEqual(host.bounds.size, bounds.size, file: file, line: line)
        let bitmap = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: bounds), file: file, line: line)
        host.cacheDisplay(in: bounds, to: bitmap)
        var colors = Set<String>()
        for x in stride(from: 12, to: bitmap.pixelsWide, by: 17) {
            for y in stride(from: 12, to: bitmap.pixelsHigh, by: 17) {
                if let color = bitmap.colorAt(x: x, y: y) { colors.insert(color.description) }
            }
        }
        XCTAssertGreaterThan(colors.count, 2, "Expected rendered controls and text", file: file, line: line)
    }
}
