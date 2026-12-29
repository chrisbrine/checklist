import AppKit
import ChecklistTestViews
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTrustedControls

@MainActor
final class CL1014MediaAndStripTests: XCTestCase {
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

    func testStripGuardStopsIdlePollingAndCleansUpOnDeinit() async throws {
        _ = NSApplication.shared
        let surface = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 60))
        let window = NSWindow(contentRect: surface.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = surface
        defer { window.close() }
        var visibilityChecks = 0
        var gate: StripGuard? = StripGuard(visible: { view in visibilityChecks += 1; return view === surface })
        weak let weakGate = gate
        gate?.current = { true }
        gate?.start(surface)
        XCTAssertEqual(surface.trackingAreas.count, 1)
        try await Task.sleep(for: .milliseconds(650))
        XCTAssertEqual(gate?.isTimerRunning, false, "StripGuard timer must stop once settled and idle")
        let checksAfterIdle = visibilityChecks
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertEqual(visibilityChecks, checksAfterIdle, "No idle CGWindowList polling after timer stops")
        gate = nil
        XCTAssertNil(weakGate)
        XCTAssertTrue(surface.trackingAreas.isEmpty, "deinit must remove tracking area and stop monitors")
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
