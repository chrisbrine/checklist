import AppKit
import ChecklistStyle
import SwiftUI
import UserNotifications

public extension View {
    func checklistWorkspacePreferences() -> some View {
        modifier(WorkspaceAppearance())
    }
}

private struct WorkspaceAppearance: ViewModifier {
    @AppStorage("checklist.textScale", store: .standard) private var textScale = 1.0
    @Environment(\.dynamicTypeSize) private var typeSize

    func body(content: Content) -> some View {
        let preferred = WorkspaceTextScale.adjusted(textScale)
        let scale = typeSize.isAccessibilitySize ? max(1.65, preferred) : preferred
        content.font(.system(size: TextRole.body.size * scale)).environment(\.checklistTextScale, scale)
    }
}

@MainActor
package func requestBadgePermission() async {
    let center = UNUserNotificationCenter.current()
    guard await center.notificationSettings().authorizationStatus == .notDetermined else { return }
    _ = try? await center.requestAuthorization(options: [.badge, .alert])
}
