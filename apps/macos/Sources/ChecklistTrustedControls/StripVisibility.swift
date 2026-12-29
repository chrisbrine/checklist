import AppKit

/// A visibility bit alone is insufficient. Use the WindowServer's front-to-back order,
/// including windows from other processes and transient menus, in global screen coordinates.
@MainActor package enum StripVisibility {
    static func foreground(_ window: NSWindow) -> Bool {
        NSApp.isActive && window.isKeyWindow && window.isOnActiveSpace && window.isVisible &&
            !window.isMiniaturized && window.attachedSheet == nil && window.alphaValue == 1 &&
            window.occlusionState.contains(.visible)
    }

    package static func clear(_ view: NSView) -> Bool {
        guard let session = CGSessionCopyCurrentDictionary() as? [String: Any],
              session["CGSSessionScreenIsLocked"] as? Bool != true,
              let window = view.window, foreground(window), !view.isHiddenOrHasHiddenAncestor,
              !view.bounds.isEmpty, view.visibleRect.contains(view.bounds),
              let top = NSScreen.screens.first?.frame.maxY else { return false }
        let rect = window.convertToScreen(view.convert(view.bounds, to: nil))
        // The Dock icons need not have a separate row from its screen-sized backdrop.
        guard NSScreen.screens.contains(where: { $0.visibleFrame.contains(rect) }),
              let windows = CGWindowListCopyWindowInfo(
                  [.optionOnScreenOnly, .optionOnScreenAboveWindow, .optionIncludingWindow],
                  CGWindowID(window.windowNumber)
              ) as? [[String: Any]] else { return false }
        let flipped = CGRect(x: rect.minX, y: top - rect.maxY, width: rect.width, height: rect.height)
        let screens = NSScreen.screens.map { screen in
            CGRect(x: screen.frame.minX, y: top - screen.frame.maxY, width: screen.frame.width, height: screen.frame.height)
        }
        return uncovered(flipped, window: window.windowNumber, windows: windows, desktop: DesktopWindows(screens: screens))
    }

    static func uncovered(_ rect: CGRect, window: Int, windows: [[String: Any]], desktop: DesktopWindows = .init(screens: [])) -> Bool {
        for row in windows {
            guard let number = row[kCGWindowNumber as String] as? Int else { return false }
            if number == window { return true }
            guard let bounds = row[kCGWindowBounds as String] as? NSDictionary,
                  let frame = CGRect(dictionaryRepresentation: bounds) else { return false }
            if frame.intersects(rect), (row[kCGWindowAlpha as String] as? Double) != 0,
               !desktop.systemSurface(row, frame: frame) { return false }
        }
        return false
    }
}

/// The WindowServer includes the mouse sprite and Dock's desktop-sized surface
/// above ordinary windows. Match process identity as well as the public row, caching verified PIDs.
struct DesktopWindows {
    let screens: [CGRect]
    var identify: @MainActor (pid_t) -> Owner? = owner
    enum Owner { case dock, server }

    private static let windowServerUID: uid_t? = getpwnam("_windowserver")?.pointee.pw_uid

    @MainActor
    private final class PidCache {
        static let shared = PidCache()
        private var dock: (pid: pid_t, at: TimeInterval)?
        private var server: (pid: pid_t, at: TimeInterval)?
        private var observer: NSObjectProtocol?
        private static let ttl: TimeInterval = 5

        private init() {
            observer = NSWorkspace.shared.notificationCenter.addObserver(
                forName: NSWorkspace.didTerminateApplicationNotification, object: nil, queue: .main
            ) { [weak self] note in
                let pid = (note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.processIdentifier
                MainActor.assumeIsolated {
                    guard let self, let pid else { return }
                    if self.dock?.pid == pid { self.dock = nil }
                    if self.server?.pid == pid { self.server = nil }
                }
            }
        }

        func lookup(_ pid: pid_t, resolve: (pid_t) -> Owner?) -> Owner? {
            let now = ProcessInfo.processInfo.systemUptime
            if let dock, dock.pid == pid, now - dock.at < Self.ttl { return .dock }
            if let server, server.pid == pid, now - server.at < Self.ttl { return .server }
            guard let found = resolve(pid) else { return nil }
            switch found {
            case .dock: dock = (pid, now)
            case .server: server = (pid, now)
            }
            return found
        }

        func reset() { (dock, server) = (nil, nil) }
    }

    @MainActor static func resetPidCache() { PidCache.shared.reset() }
    @MainActor static func lookupPid(_ pid: pid_t, resolve: (pid_t) -> Owner?) -> Owner? {
        PidCache.shared.lookup(pid, resolve: resolve)
    }

    @MainActor
    func systemSurface(_ row: [String: Any], frame: CGRect) -> Bool {
        guard row[kCGWindowAlpha as String] as? Double == 1,
              let pid = row[kCGWindowOwnerPID as String] as? pid_t,
              let layer = row[kCGWindowLayer as String] as? Int32,
              let name = row[kCGWindowOwnerName as String] as? String else { return false }
        if layer == CGWindowLevelForKey(.dockWindow), name == "Dock", screens.contains(frame) {
            return identify(pid) == .dock
        }
        return layer == CGWindowLevelForKey(.cursorWindow) && name == "Window Server" &&
            frame.width <= 128 && frame.height <= 128 && identify(pid) == .server
    }

    @MainActor
    private static func owner(_ pid: pid_t) -> Owner? {
        PidCache.shared.lookup(pid, resolve: resolveOwner)
    }

    static func resolveOwner(_ pid: pid_t) -> Owner? {
        if let app = NSRunningApplication(processIdentifier: pid),
           app.bundleIdentifier == "com.apple.dock",
           app.executableURL?.path == "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock" { return .dock }
        guard let wsUID = windowServerUID else { return nil }
        var process = kinfo_proc()
        var size = MemoryLayout.size(ofValue: process)
        var query = [CTL_KERN, KERN_PROC, KERN_PROC_PID, pid]
        guard sysctl(&query, 4, &process, &size, nil, 0) == 0, size == MemoryLayout<kinfo_proc>.size,
              process.kp_eproc.e_ucred.cr_uid == wsUID else { return nil }
        let name = withUnsafeBytes(of: process.kp_proc.p_comm) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
        return name == "WindowServer" ? .server : nil
    }
}
