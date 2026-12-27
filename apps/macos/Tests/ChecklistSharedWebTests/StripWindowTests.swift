@testable import ChecklistTrustedControls
import AppKit
import ChecklistStyle
import ChecklistTestViews
import XCTest
@testable import ChecklistSharedWeb

@MainActor final class StripWindowTests: XCTestCase {
    func testOnlyTargetedAccessibleActivationOnSettledStrip() async throws {
        _ = NSApplication.shared
        let surface = NSView(frame: NSRect(x: 0, y: 0, width: 480, height: 80))
        let window = NSWindow(contentRect: surface.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = surface
        let gate = StripGuard(visible: { $0 === surface }) // Isolate AppKit routing from WindowServer in the offscreen test.
        defer { gate.stop(); window.close() }
        gate.start(surface)
        gate.current = { true }
        var effects = 0
        let button = create("accepted", 160, gate, surface) { effects += 1 }
        let title = create("title", 0, gate, surface) { XCTFail("Neutral focus cannot decide") }
        gate.neutral()
        XCTAssertTrue(window.firstResponder === title)
        XCTAssertTrue(button.hit)
        XCTAssertFalse(title.accessibilityPerformPress())
        XCTAssertFalse(button.accessibilityPerformPress())
        XCTAssertTrue(window.firstResponder === button)
        XCTAssertFalse(button.accessibilityPerformPress())
        try await Task.sleep(for: .milliseconds(560))
        XCTAssertTrue(button.accessibilityPerformPress())
        XCTAssertFalse(button.accessibilityPerformPress())
        XCTAssertEqual(effects, 1)
        gate.neutral()
        XCTAssertTrue(window.firstResponder === title)
        let cover = NSButton(frame: button.frame)
        surface.addSubview(cover)
        XCTAssertFalse(button.hit)
        XCTAssertFalse(button.accessibilityPerformPress())
        XCTAssertEqual(effects, 1)
    }

    func testNonLoopPosterNeedsNativePlay() async throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("poster-\(UUID()).mp4")
        defer { try? FileManager.default.trashItem(at: url, resultingItemURL: nil) }
        try await PageClip.movie(1, size: (128, 128)).write(to: url)
        let reel = try await TakeReel.open(url)
        XCTAssertFalse(reel.isStill)
        let view = WitnessView(frame: NSRect(x: 0, y: 0, width: 64, height: 64))
        let playback = Task { try await view.play(reel, rate: 8, autoplay: false) }
        let timeout = Task {
            try await Task.sleep(for: .seconds(2))
            playback.cancel()
        }
        defer { timeout.cancel() }
        let result = try? await playback.value
        XCTAssertEqual(result, false, "A poster must stop before playback, even if the window is hidden")
        let next = try await reel.next(1)
        XCTAssertEqual(next.first?.number, 1)
    }

    func testWitnessViewSkipsOffscreenLoopAndCompletesWhenVisible() async throws {
        _ = NSApplication.shared
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("witness-\(UUID()).mp4")
        defer { try? FileManager.default.trashItem(at: url, resultingItemURL: nil) }
        try await PageClip.movie(1, size: (128, 128)).write(to: url)
        let view = WitnessView(frame: NSRect(x: 0, y: 0, width: 36, height: 36))
        let window = NSWindow(contentRect: view.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = view
        defer { window.close() }
        let offscreen = try await TakeReel.open(url)
        let hidden = try await view.play(offscreen, rate: 8, autoplay: true, isVisible: { _ in false })
        XCTAssertFalse(hidden)
        XCTAssertNotNil(view.drawn)
        let nextFrame = try await offscreen.next(1).first?.number
        XCTAssertEqual(nextFrame, 1, "Offscreen witness must stop after frame 0")
        let onscreen = try await TakeReel.open(url)
        let seen = try await view.play(onscreen, rate: 8, autoplay: true, isVisible: { _ in true })
        XCTAssertTrue(seen)
        XCTAssertNotNil(view.drawn)
    }

    private func create(_ key: String, _ x: CGFloat, _ gate: StripGuard, _ surface: NSView, activate: @escaping () -> Void) -> DecisionButton {
        let button = DecisionButton(frame: NSRect(x: x, y: 10, width: 130, height: 28))
        button.key = key
        button.title = key
        button.gate = gate
        button.activate = activate
        gate.register(button)
        surface.addSubview(button)
        return button
    }
}
