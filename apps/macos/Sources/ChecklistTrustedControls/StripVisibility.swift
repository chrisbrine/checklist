import AppKit

/// A visibility bit alone is insufficient. Use the WindowServer's front-to-back order,
/// including windows from other processes and transient menus, in global screen coordinates.
@MainActor package enum StripVisibility {
    private static func foreground(_ window: NSWindow) -> Bool {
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
              let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] else { return false }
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
/// above ordinary windows. Match process identity as well as the public row.
struct DesktopWindows {
    let screens: [CGRect]
    var identify: (pid_t) -> Owner? = owner
    enum Owner { case dock, server }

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

    private static func owner(_ pid: pid_t) -> Owner? {
        if let app = NSRunningApplication(processIdentifier: pid),
           app.bundleIdentifier == "com.apple.dock",
           app.executableURL?.path == "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock" { return .dock }
        var process = kinfo_proc()
        var size = MemoryLayout.size(ofValue: process)
        var query = [CTL_KERN, KERN_PROC, KERN_PROC_PID, pid]
        guard sysctl(&query, 4, &process, &size, nil, 0) == 0, size == MemoryLayout<kinfo_proc>.size,
              let account = getpwuid(process.kp_eproc.e_ucred.cr_uid),
              String(cString: account.pointee.pw_name) == "_windowserver" else { return nil }
        let name = withUnsafeBytes(of: process.kp_proc.p_comm) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
        return name == "WindowServer" ? .server : nil
    }
}
