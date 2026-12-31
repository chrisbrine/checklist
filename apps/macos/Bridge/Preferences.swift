import AppKit
import Carbon.HIToolbox
import UserNotifications

public typealias DesktopAction = @convention(c) (Int32, UnsafePointer<UInt8>?, Int) -> Void

private struct Preferences: Decodable {
    let shortcut: String?
    let tray, alerts: Bool
}

@_cdecl("checklist_preferences")
@MainActor public func checklistPreferences(_ bytes: UnsafePointer<UInt8>, _ size: Int, _ send: DesktopAction) -> Int32 {
    guard let value = try? JSONDecoder().decode(Preferences.self, from: Data(bytes: bytes, count: size)) else { return 0 }
    let controller = MacWindow.shared
    controller.send = send
    Alerts.shared.observe()
    let shortcut = value.shortcut.flatMap(captureKey)
    guard value.shortcut == nil || shortcut != nil else { return 0 }
    return controller.configure(shortcut, visible: value.tray) ? 1 : 0
}

private func captureKey(_ shortcut: String) -> QuickCaptureShortcut? {
    let keys = ["A","S","D","F","H","G","Z","X","C","V","","B","Q","W","E","R","Y","T",
                "","","","","","","","","","","","","","O","U","","I","P","","L","J","","K","","","","","N","M"]
    let parts = shortcut.components(separatedBy: "+")
    guard let label = parts.last, !label.isEmpty, let code = keys.firstIndex(of: label) else { return nil }
    let masks = ["Control": controlKey, "Alt": optionKey, "Shift": shiftKey, "Meta": cmdKey]
    let flags = parts.dropLast().reduce(0) { $0 | (masks[$1] ?? 0) }
    return QuickCaptureShortcut(keyCode: UInt32(code), modifiers: UInt32(flags), label: label)
}

@MainActor final class Alerts: NSObject, UNUserNotificationCenterDelegate {
    static let shared = Alerts()
    private let center = UNUserNotificationCenter.current()

    func observe() {
        center.delegate = self
        Task {
            let settings = await center.notificationSettings()
            MacWindow.shared.send?(10 + Int32(settings.authorizationStatus.rawValue), nil, 0)
        }
    }

    func post(_ fields: [String: String]) async throws {
        guard try await center.requestAuthorization(options: [.alert, .sound]) else { observe(); return }
        observe()
        let content = UNMutableNotificationContent()
        content.title = fields["title"] ?? "Checklist"
        content.body = fields["body"] ?? ""
        content.userInfo = fields
        let target = [fields["kind"] ?? "ticket", fields["project_id"] ?? "", fields["task_id"] ?? ""]
        let identifier = try JSONEncoder().encode(target).sha256
        center.removeDeliveredNotifications(withIdentifiers: [identifier])
        try await center.add(UNNotificationRequest(identifier: identifier, content: content, trigger: nil))
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse, withCompletionHandler done: @escaping () -> Void) {
        let fields = response.notification.request.content.userInfo
        let project = fields["project_id"] as? String ?? ""
        let task = fields["task_id"] as? String ?? ""
        let action: Int32 = fields["kind"] as? String == "request" ? 7 : 6
        Task { @MainActor in
            guard let data = try? JSONEncoder().encode([project, task]) else { return }
            data.withUnsafeBytes { MacWindow.shared.send?(action, $0.bindMemory(to: UInt8.self).baseAddress, data.count) }
        }
        done()
    }
}

@_cdecl("checklist_alert")
@MainActor public func checklistAlert(_ bytes: UnsafePointer<UInt8>, _ size: Int) {
    guard let fields = try? JSONDecoder().decode([String: String].self, from: Data(bytes: bytes, count: size)) else { return }
    Task { do { try await Alerts.shared.post(fields) } catch { Alerts.shared.observe() } }
}

struct BuildIdentity: Codable {
    let number: Int
    let source: String

    static func check(_ info: [String: Any], icon: Bool, previous: Self?) throws -> Self {
        guard icon, info["CFBundleIconFile"] as? String == "AppIcon",
              let network = info["NSLocalNetworkUsageDescription"] as? String,
              !network.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              let version = info["CFBundleVersion"] as? String, let number = Int(version), number > 0,
              let source = info["ChecklistSourceFingerprint"] as? String, source.utf8.count == 64
        else { throw ClientError.credentialMismatch }
        let current = Self(number: number, source: source)
        if let previous, !current.advances(previous) {
            throw ClientError.credentialMismatch
        }
        return current
    }

    private func advances(_ previous: Self) -> Bool {
        number > previous.number || (number == previous.number && previous.source == source)
    }

    @MainActor static func inspect() {
        let key = "lastChecklistBuildIdentity"
        let previous = UserDefaults.standard.data(forKey: key).flatMap { try? JSONDecoder().decode(Self.self, from: $0) }
        let bundle = Bundle.main
        let icon = bundle.url(forResource: "AppIcon", withExtension: "icns").flatMap { NSImage(contentsOf: $0) }
        do {
            let current = try check(bundle.infoDictionary ?? [:], icon: icon?.isValid == true, previous: previous)
            NSApp.applicationIconImage = icon
            UserDefaults.standard.set(try JSONEncoder().encode(current), forKey: key)
        } catch { NSLog("Check the Checklist icon, local network declaration and build number.") }
    }
}

@MainActor final class DesktopLifecycle: NSObject {
    static let shared = DesktopLifecycle()

    func observe() {
        let workspace = NSWorkspace.shared.notificationCenter
        for name in [NSWorkspace.willSleepNotification, NSWorkspace.sessionDidResignActiveNotification] {
            workspace.addObserver(self, selector: #selector(pause), name: name, object: nil)
        }
        for name in [NSWorkspace.didWakeNotification, NSWorkspace.sessionDidBecomeActiveNotification] {
            workspace.addObserver(self, selector: #selector(resume), name: name, object: nil)
        }
        NotificationCenter.default.addObserver(self, selector: #selector(resume),
            name: NSApplication.didBecomeActiveNotification, object: nil)
        for name in [NSApplication.didResignActiveNotification, NSApplication.didHideNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(occluded), name: name, object: nil)
        }
        for name in [NSWindow.didChangeOcclusionStateNotification, NSWindow.didBecomeKeyNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(occlusionChanged),
                name: name, object: nil)
        }
        let center = DistributedNotificationCenter.default()
        center.addObserver(self, selector: #selector(pause), name: .init("com.apple.screenIsLocked"), object: nil)
        center.addObserver(self, selector: #selector(resume), name: .init("com.apple.screenIsUnlocked"), object: nil)
    }

    static func isAppVisible(locked: Bool, active: Bool, hidden: Bool, windowOccluded: Bool) -> Bool {
        !locked && active && !hidden && !windowOccluded
    }

    private static func resumeCode(_ name: Notification.Name, locked: Bool) -> Int32 {
        if locked { return 20 }
        return name == NSApplication.didBecomeActiveNotification ? 24 : 21
    }

    static func verifyVisibilityRules() -> Bool {
        isAppVisible(locked: false, active: true, hidden: false, windowOccluded: false)
            && !isAppVisible(locked: true, active: true, hidden: false, windowOccluded: false)
            && !isAppVisible(locked: false, active: false, hidden: false, windowOccluded: false)
            && !isAppVisible(locked: false, active: true, hidden: true, windowOccluded: false)
            && !isAppVisible(locked: false, active: true, hidden: false, windowOccluded: true)
            && resumeCode(NSApplication.didBecomeActiveNotification, locked: false) == 24
            && resumeCode(NSApplication.didBecomeActiveNotification, locked: true) == 20
            && resumeCode(NSWorkspace.didWakeNotification, locked: false) == 21
            && resumeCode(.init("com.apple.screenIsUnlocked"), locked: false) == 21
    }

    private func currentWindowVisible(locked: Bool) -> Bool {
        guard let window = MacWindow.shared.web?.window else { return false }
        let shown = window.isVisible && !window.isMiniaturized && window.occlusionState.contains(.visible)
        return Self.isAppVisible(locked: locked, active: NSApp.isActive, hidden: NSApp.isHidden, windowOccluded: !shown)
    }

    @objc private func pause(_ notification: Notification) {
        MacWindow.shared.dismissPreview()
        MacWindow.shared.send?(20, nil, 0)
    }

    @objc private func resume(_ notification: Notification) {
        let locked = checklistSessionLocked() == 1
        MacWindow.shared.send?(Self.resumeCode(notification.name, locked: locked), nil, 0)
        let visible = currentWindowVisible(locked: locked)
        MacWindow.shared.send?(visible ? 23 : 22, nil, 0)
    }

    @objc private func occluded(_ notification: Notification) {
        MacWindow.shared.send?(22, nil, 0)
    }

    @objc private func occlusionChanged(_ notification: Notification) {
        guard let window = notification.object as? NSWindow,
              window === MacWindow.shared.web?.window,
              window.isKeyWindow || NSApp.keyWindow == nil else { return }
        let visible = currentWindowVisible(locked: checklistSessionLocked() == 1)
        MacWindow.shared.send?(visible ? 23 : 22, nil, 0)
    }
}

@_cdecl("checklist_reduce_motion")
public func checklistReduceMotion() -> Int32 {
    NSWorkspace.shared.accessibilityDisplayShouldReduceMotion ? 1 : 0
}

@_cdecl("checklist_dismiss_preview")
@MainActor public func checklistDismissPreview() { MacWindow.shared.dismissPreview() }

@_cdecl("checklist_session_locked")
public func checklistSessionLocked() -> Int32 {
    let session = CGSessionCopyCurrentDictionary() as? [String: Any]
    return session?["CGSSessionScreenIsLocked"] as? Bool == true ? 1 : 0
}

// The desktop Cargo test links this same bridge into an isolated main-thread
// AppKit process. No installed application, key store or visible window is used.
@_cdecl("checklist_preview_fixture")
@MainActor public func checklistPreviewFixture() -> Int32 {
    _ = NSApplication.shared
    let data = Data("Checklist preview".utf8)
    let preview = Preview()
    do {
        try preview.probe(["status": 200, "type": "text/plain", "bytes_base64": data.base64EncodedString()],
                          digest: data.sha256)
        let info = ["CFBundleIconFile": "AppIcon", "NSLocalNetworkUsageDescription": "Local connection",
                    "CFBundleVersion": "2", "ChecklistSourceFingerprint": data.sha256]
        let previous = BuildIdentity(number: 1, source: Data().sha256)
        let current = try BuildIdentity.check(info, icon: true, previous: previous)
        let stale = BuildIdentity(number: 2, source: previous.source)
        guard preview.releases == 2, current.number == 2,
              (0...1).contains(checklistReduceMotion()),
              DesktopLifecycle.verifyVisibilityRules(),
              (try? BuildIdentity.check(info, icon: false, previous: previous)) == nil,
              (try? BuildIdentity.check(info, icon: true, previous: stale)) == nil,
              (try? BuildIdentity.check(info.filter { $0.key != "NSLocalNetworkUsageDescription" },
                                        icon: true, previous: previous)) == nil else { return 0 }
        return 1
    } catch { return 0 }
}
