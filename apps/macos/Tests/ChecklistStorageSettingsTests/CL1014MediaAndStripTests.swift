import AppKit
import ChecklistTestViews
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTrustedControls

@MainActor
private final class VisibilityFlag { var clear = true }

private final class OcclusionTestWindow: NSWindow {
    var visibleState = true
    override var occlusionState: OcclusionState { visibleState ? [.visible] : [] }
    func setVisible(_ shown: Bool) {
        visibleState = shown
        NotificationCenter.default.post(name: NSWindow.didChangeOcclusionStateNotification, object: self)
    }
}

@MainActor
final class CL1014MediaAndStripTests: XCTestCase {
    private func makeStripHost() -> (NSView, NSWindow) {
        _ = NSApplication.shared
        let surface = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 60))
        let window = NSWindow(contentRect: surface.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = surface
        return (surface, window)
    }

    private func makeButton(_ key: String, _ x: CGFloat, _ gate: StripGuard, _ surface: NSView,
                            activate: @escaping () -> Void) -> DecisionButton {
        let button = DecisionButton(frame: NSRect(x: x, y: 10, width: 120, height: 28))
        button.key = key
        button.title = key
        button.gate = gate
        button.activate = activate
        gate.register(button)
        surface.addSubview(button)
        return button
    }

    func testVerifiedThumbnailAcceptsHDVideoOver1024pxAndWakesPlayWithoutSpin() async throws {
        _ = NSApplication.shared
        let url = FileManager.default.temporaryDirectory.appending(path: "cl1014-hd-\(UUID()).mp4")
        defer { try? FileManager.default.trashItem(at: url, resultingItemURL: nil) }
        try await PageClip.movie(1, size: (1280, 720)).write(to: url)
        let view = WitnessView(frame: NSRect(x: 0, y: 0, width: 64, height: 64))
        let window = NSWindow(contentRect: view.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = view
        defer { window.close() }
        try await view.showPoster(url)
        XCTAssertNotNil(view.drawn, "HD 1280x720 (>1024px) video must render poster thumbnail")

        let loader = VerifiedThumbnail.Loader()
        loader.setPlay(false)
        var resumed = false
        let waiter = Task {
            try await loader.waitForPlay()
            resumed = true
        }
        try await Task.sleep(for: .milliseconds(60))
        XCTAssertFalse(resumed)
        loader.setPlay(true)
        try await waiter.value
        XCTAssertTrue(resumed)
    }

    func testStripGuardStopsWhenOccludedAndRearmsOnOcclusionClearWithoutKeyChange() async throws {
        _ = NSApplication.shared
        let surface = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 60))
        let window = OcclusionTestWindow(contentRect: surface.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = surface
        defer { window.close() }
        var checks = 0, effects = 0
        let gate = StripGuard(visible: { view in checks += 1; return view === surface })
        defer { gate.stop() }
        let button = makeButton("accepted", 10, gate, surface) { effects += 1 }
        gate.start(surface)
        gate.current = { true }
        XCTAssertTrue(window.makeFirstResponder(button))
        try await Task.sleep(for: .milliseconds(500))
        window.setVisible(false)
        XCTAssertFalse(gate.isTimerRunning, "Occluded window must stop StripGuard timer to 0 Hz")
        let checksWhileOccluded = checks
        try await Task.sleep(for: .milliseconds(250))
        XCTAssertEqual(checks, checksWhileOccluded, "Zero visibility checks while occluded")
        // Clearing occlusion without any key/active notification must re-arm and settle cleanly.
        window.setVisible(true)
        XCTAssertTrue(gate.isTimerRunning, "Clearing occlusion must restart StripGuard timer")
        XCTAssertFalse(button.accessibilityPerformPress(), "Must not accept before 400 ms after occlusion clears")
        try await Task.sleep(for: .milliseconds(520))
        XCTAssertTrue(button.accessibilityPerformPress(), "Must accept once settled after occlusion clears")
        XCTAssertEqual(effects, 1)
    }

    func testStripGuardZeroCGWindowListWhenNotCurrentAndRearmsWhenCurrentTurnsTrue() async throws {
        let (surface, window) = makeStripHost()
        defer { window.close() }
        var ready = false, checks = 0, effects = 0
        let gate = StripGuard(visible: { view in checks += 1; return view === surface })
        defer { gate.stop() }
        let button = makeButton("accepted", 10, gate, surface) { effects += 1 }
        gate.start(surface)
        gate.current = { ready }
        XCTAssertTrue(window.makeFirstResponder(button))
        try await Task.sleep(for: .milliseconds(350))
        XCTAssertEqual(checks, 0, "visible(surface) must never run while current() is false")
        ready = true
        try await Task.sleep(for: .milliseconds(780))
        XCTAssertGreaterThan(checks, 0, "StripGuard must detect current() flipping true without stalling")
        XCTAssertTrue(button.accessibilityPerformPress(), "Settled strip must accept once current() turned true")
        XCTAssertEqual(effects, 1)
    }

    func testStripGuardEnforces400msAfterOverlayUncoverAndPreservesStableOneClick() async throws {
        let (surface, window) = makeStripHost()
        defer { window.close() }
        let flag = VisibilityFlag()
        var effects = 0
        var gate: StripGuard? = StripGuard(visible: { view in flag.clear && view === surface })
        weak let weakGate = gate
        let button = makeButton("accepted", 10, gate!, surface) { effects += 1 }
        gate?.start(surface)
        gate?.current = { true }
        XCTAssertTrue(window.makeFirstResponder(button))
        // Stay settled beyond 650 ms: continuous visibility proof keeps one-click ready with zero hover lockout.
        try await Task.sleep(for: .milliseconds(650))
        XCTAssertTrue(button.accessibilityPerformPress(), "Already-stable strip must accept immediately without lockout")
        XCTAssertEqual(effects, 1)
        try await Task.sleep(for: .milliseconds(500))
        // Simulate a non-activating overlay covering then uncovering the strip.
        flag.clear = false
        try await Task.sleep(for: .milliseconds(150))
        flag.clear = true
        try await Task.sleep(for: .milliseconds(180))
        XCTAssertFalse(button.accessibilityPerformPress(), "Click < 400 ms after overlay uncover must be rejected")
        try await Task.sleep(for: .milliseconds(380))
        XCTAssertTrue(button.accessibilityPerformPress(), "Click >= 400 ms continuous unobstructed visibility must succeed")
        XCTAssertEqual(effects, 2)
        gate = nil
        XCTAssertNil(weakGate, "StripGuard must deallocate cleanly via deinit")
    }

    func testDesktopWindowsCachesSystemSurfacePIDs() {
        DesktopWindows.resetPidCache()
        defer { DesktopWindows.resetPidCache() }
        var resolves = 0
        let resolve: (pid_t) -> DesktopWindows.Owner? = { pid in
            resolves += 1
            return pid == 42 ? .dock : (pid == 99 ? .server : nil)
        }
        XCTAssertEqual(DesktopWindows.lookupPid(42, resolve: resolve), .dock)
        XCTAssertEqual(DesktopWindows.lookupPid(42, resolve: resolve), .dock)
        XCTAssertEqual(DesktopWindows.lookupPid(99, resolve: resolve), .server)
        XCTAssertEqual(DesktopWindows.lookupPid(99, resolve: resolve), .server)
        XCTAssertEqual(resolves, 2, "Cached Dock and WindowServer PIDs must skip repeat sysctl/app lookups")
        DesktopWindows.resetPidCache()
        XCTAssertEqual(DesktopWindows.lookupPid(42, resolve: resolve), .dock)
        XCTAssertEqual(resolves, 3)
    }
}
