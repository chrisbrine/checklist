import AppKit
import ChecklistStyle
import SwiftUI
import UserNotifications

struct DesktopAlertSettingsView: View {
    @Bindable var preferences: DesktopAlertPreferences
    let installation: String?
    let projects: [StorageProject]
    let changed: () -> Void
    @State private var authorization: UNAuthorizationStatus?
    @State private var error: String?

    var body: some View {
        Section("Desktop alerts") {
            Toggle("Enable desktop alerts on this Mac", isOn: $preferences.enabled)
            Picker("App default", selection: $preferences.mode) {
                ForEach([DesktopAlertMode.needsYou, .all], id: \.self) { mode in Text(mode.title).tag(mode) }
            }
            if let installation {
                ForEach(projects) { project in projectPicker(project, installation: installation) }
            }
            permission
            if let error { Text(error).foregroundStyle(.secondary) }
        }
        .task { await refresh() }
        .onChange(of: preferences.enabled) { _, _ in changed() }
        .onChange(of: preferences.mode) { _, _ in changed() }
    }

    @ViewBuilder private var permission: some View {
        switch authorization {
        case .authorized, .provisional: Text("macOS allows desktop alerts.").foregroundStyle(.secondary)
        case .denied:
            Button("Open Notifications settings") {
                if let url = URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension") {
                    NSWorkspace.shared.open(url)
                }
            }
        case .notDetermined:
            Button("Allow desktop alerts in macOS…") { Task { await requestPermission() } }
        default: EmptyView()
        }
    }

    private func projectPicker(_ project: StorageProject, installation: String) -> some View {
        Picker(project.name, selection: Binding(get: {
            preferences.projectMode(project.id, installation: installation)
        }, set: { mode in
            preferences.setProject(project.id, installation: installation, mode: mode)
            changed()
        })) {
            ForEach(DesktopAlertMode.allCases, id: \.self) { mode in Text(mode.title).tag(mode) }
        }
    }

    private func requestPermission() async {
        do {
            if try await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .badge]) {
                preferences.enabled = true
            }
            error = nil
        } catch { self.error = "macOS could not change Checklist’s notification permission." }
        await refresh()
    }

    private func refresh() async {
        authorization = await UNUserNotificationCenter.current().notificationSettings().authorizationStatus
    }
}
