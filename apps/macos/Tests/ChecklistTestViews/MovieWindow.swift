import AppKit
import XCTest

/// WebKit defers media I/O while detached. Let it draw into a window outside
/// every screen without activating it or accepting input.
@MainActor
package final class MovieWindow: NSWindow {
    override package var canBecomeKey: Bool { false }
    override package var canBecomeMain: Bool { false }
    override package var occlusionState: OcclusionState { [.visible] }

    package func host(_ page: NSView) throws {
        setFrameOrigin(NSPoint(x: (NSScreen.screens.map { $0.frame.minX }.min() ?? 0) - 6000, y: -6000))
        level = .init(rawValue: Int(CGWindowLevelForKey(.desktopWindow)) - 10)
        isReleasedWhenClosed = false
        ignoresMouseEvents = true
        collectionBehavior = [.ignoresCycle, .stationary]
        guard !NSScreen.screens.contains(where: { frame.intersects($0.frame) }) else { throw CocoaError(.featureUnsupported) }
        contentView = page
        orderBack(nil)
        XCTAssertFalse(isKeyWindow)
    }
}

/// The web page that the app of this build gets.
package func packagedPage() throws -> URL {
    if let path = ProcessInfo.processInfo.environment["CHECKLIST_WEB_APP_DIR"] { return URL(fileURLWithPath: path, isDirectory: true) }
    var root = URL(fileURLWithPath: #filePath)
    for _ in 0..<3 { root.deleteLastPathComponent() }
    let release = root.appendingPathComponent("WebApp")
    guard FileManager.default.fileExists(atPath: release.path) else {
        throw XCTSkip("Stage the shared page with apps/web/build.sh and set CHECKLIST_WEB_APP_DIR")
    }
    return release
}
