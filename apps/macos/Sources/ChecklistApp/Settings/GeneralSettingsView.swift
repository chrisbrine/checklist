import AppKit
import ChecklistStyle
import ChecklistTransport
import SwiftUI
import UserNotifications

public struct ApplicationSettingsView<ConnectionContent: View>: View {
    let client: ChecklistClient?
    let identity: ServiceIdentity?
    let status: String
    let projects: [StorageProject]
    let alerts: DesktopAlertPreferences
    let open: (StorageLink) -> Void
    let refresh: () -> Void
    let alertsChanged: () -> Void
    let connection: ConnectionContent
    let extraGeneral: AnyView?
    let storageRefreshID: UUID?
    let integrationRefreshID: UUID?
    let integrationsAvailable: Bool
    @State private var settingsStorageReader = UUID()
    @AppStorage("settingsSection") private var selection = "general"

    public init(context: SettingsContext, extraGeneral: AnyView? = nil, @ViewBuilder connection: () -> ConnectionContent) {
        client = context.client
        identity = context.identity
        status = context.status
        projects = context.projects
        alerts = context.alerts
        open = context.open
        refresh = context.refresh
        alertsChanged = context.alertsChanged
        storageRefreshID = context.storageRefreshID
        integrationRefreshID = context.integrationRefreshID
        integrationsAvailable = context.integrationsAvailable
        self.extraGeneral = extraGeneral
        self.connection = connection()
    }

    public var body: some View {
        TabView(selection: $selection) {
            general
                .tabItem { Label("General", systemImage: "gearshape") }.tag("general")
            storage
                .tabItem { Label("Storage", systemImage: "externaldrive") }.tag("storage")
            if integrationsAvailable {
                integrations
                    .tabItem { Label("Integrations", systemImage: "puzzlepiece.extension") }.tag("integrations")
            }
            connection
                .tabItem { Label("Connection", systemImage: "network") }.tag("connection")
        }
        .padding(Spacing.control)
        .onAppear { normalizeTabSelection() }
        .onChange(of: integrationsAvailable) { _, _ in normalizeTabSelection() }
    }

    private func normalizeTabSelection() {
        let allowed = integrationsAvailable ? ["general", "storage", "integrations", "connection"] : ["general", "storage", "connection"]
        if !allowed.contains(selection) { selection = "general" }
    }

    private var general: some View {
        Form {
            Section("Checklist") {
                LabeledContent("Version", value: version)
                if let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String {
                    LabeledContent("Installed build", value: build)
                }
                LabeledContent("Service", value: status)
                if let identity { LabeledContent("Server version", value: identity.version) }
                Button("Show Mac app data in Finder", action: openDataFolder)
            }
            WorkspacePreferencesView(refresh: refresh)
            if let extraGeneral { extraGeneral }
            DesktopAlertSettingsView(preferences: alerts, installation: identity?.serverID,
                                     projects: projects.filter { !$0.archived }, changed: alertsChanged)
            if let client {
                DesignationSettingsView(client: StorageClient(client, namespace: settingsStorageReader)).id(ObjectIdentifier(client))
                DiagnosticsSettingsView(client: StorageClient(client, namespace: settingsStorageReader)).id(ObjectIdentifier(client))
            }
            Section("Agent sessions") {
                Text("Open a Checklist ticket in an enrolled Codex or Claude conversation. The actual conversation connects when it uses Checklist.")
                    .checklistFont(.callout).foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
    }

    @ViewBuilder private var storage: some View {
        if let client {
            StorageSettingsView(client: StorageClient(client, namespace: settingsStorageReader), projects: projects,
                                refreshID: storageRefreshID, open: open)
                .id(ObjectIdentifier(client))
                .administration(.storage, client: client, project: nil)
        } else {
            ContentUnavailableView("Storage unavailable", systemImage: "externaldrive",
                                   description: Text("Connect this Mac to Checklist in Connection."))
        }
    }

    @ViewBuilder private var integrations: some View {
        if let client {
            IntegrationsSettingsTab(
                client: client, projects: projects, refreshID: integrationRefreshID, namespace: settingsStorageReader
            )
            .id(ObjectIdentifier(client))
        } else {
            ContentUnavailableView("Integrations unavailable", systemImage: "puzzlepiece.extension",
                                   description: Text("Connect this Mac to Checklist in Connection."))
        }
    }

    private var version: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "Development"
    }

    private func openDataFolder() {
        let bundle = Bundle.main.bundleIdentifier ?? "org.checklist.app.remote-dev"
        let folder = URL.applicationSupportDirectory.appending(path: bundle, directoryHint: .isDirectory)
        NSWorkspace.shared.selectFile(nil, inFileViewerRootedAtPath: folder.path)
    }
}

public struct SettingsContext {
    let client: ChecklistClient?
    let identity: ServiceIdentity?
    let status: String
    let projects: [StorageProject]
    let alerts: DesktopAlertPreferences
    let open: (StorageLink) -> Void
    let refresh: () -> Void
    let alertsChanged: () -> Void
    let storageRefreshID: UUID?
    var integrationRefreshID: UUID?
    var integrationsAvailable = true

    public init(connection: Connection, projects: [StorageProject], alerts: DesktopAlertPreferences, actions: Actions,
                storageRefreshID: UUID? = nil) {
        client = connection.client
        identity = connection.identity
        status = connection.status
        self.projects = projects
        self.alerts = alerts
        open = actions.open
        refresh = actions.refresh
        alertsChanged = actions.alertsChanged
        self.storageRefreshID = storageRefreshID
    }

    public func withIntegrations(refreshID: UUID?, available: Bool) -> Self {
        var copy = self
        copy.integrationRefreshID = refreshID
        copy.integrationsAvailable = available
        return copy
    }

    public struct Connection {
        let client: ChecklistClient?
        let identity: ServiceIdentity?
        let status: String

        public init(client: ChecklistClient?, identity: ServiceIdentity?, status: String) {
            self.client = client
            self.identity = identity
            self.status = status
        }
    }

    public struct Actions {
        let open: (StorageLink) -> Void
        let refresh: () -> Void
        let alertsChanged: () -> Void

        public init(open: @escaping (StorageLink) -> Void, refresh: @escaping () -> Void, alertsChanged: @escaping () -> Void) {
            self.open = open
            self.refresh = refresh
            self.alertsChanged = alertsChanged
        }
    }
}

private struct WorkspacePreferencesView: View {
    let refresh: () -> Void
    @AppStorage("sidebarVisible") private var sidebar = true
    @AppStorage("checklist.textScale") private var textScale = 1.0
    @AppStorage("showDockBadge") private var badge = true
    @State private var badgeSuppressed = false

    var body: some View {
        Section("Workspace") {
            Toggle("Show sidebar", isOn: $sidebar)
            Toggle("Show the Needs You count on the Dock icon", isOn: $badge)
                .task(id: badge) {
                    if badge { await requestBadgePermission() }
                    badgeSuppressed = await UNUserNotificationCenter.current().notificationSettings().badgeSetting == .disabled
                }
            if badge && badgeSuppressed {
                Link("Open Notifications settings", destination: URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension")!)
            }
            Picker("Text size", selection: $textScale) {
                ForEach([0.85, 1.0, 1.15, 1.3, 1.5, 1.75, 2.0], id: \.self) { scale in
                    Text(scale, format: .percent).tag(scale)
                }
            }
            Button("Refresh current state", action: refresh)
        }
    }
}
