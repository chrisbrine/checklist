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
