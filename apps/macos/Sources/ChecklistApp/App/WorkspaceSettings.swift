import ChecklistNativeHandoff
import SwiftUI
#if canImport(ChecklistPreferences)
import ChecklistPreferences
#endif

struct WorkspaceSettings: View {
    let runtime: ChecklistRuntime
    let modal: Bool
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let watcher = runtime.windows.foreground?.watcher ?? runtime.windows.primary.watcher
        VStack(alignment: .leading, spacing: Spacing.none) {
            if modal { modalHeader }
            ApplicationSettingsView(context: context(watcher), extraGeneral: AnyView(Group {
                QuickCapturePreferences(controller: runtime.quick)
                ProviderReadinessSettings(model: watcher)
            })) {
                ConnectionView(connection: runtime.connection)
            }
        }
        .defaultAppStorage(.standard)
    }

    private var modalHeader: some View {
        VStack(spacing: Spacing.none) {
            HStack {
                Text("Settings").checklistFont(.title).accessibilityAddTraits(.isHeader)
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            .padding(Spacing.control)
            Divider()
        }
    }

    private func context(_ watcher: WatchModel) -> SettingsContext {
        let connection = runtime.connection
        let projects = (watcher.projects.value ?? []).map {
            let path = $0.value["workspace_path"].string ?? $0.value["local_workspace_path"].string ?? $0.value["workspace_binding"]["local_path"].string
            return StorageProject(id: $0.id.project, name: $0.title, archived: $0.value["archived"].bool == true, workspacePath: path)
        }
        return SettingsContext(connection: connection.settingsStatus, projects: projects,
                               alerts: runtime.alertPreferences, actions: .init(open: runtime.open,
                                   refresh: watcher.refresh, alertsChanged: runtime.refreshAlerts),
                               storageRefreshID: watcher.storageInvalidationID)
            .withIntegrations(refreshID: watcher.integrationInvalidationID,
                              available: watcher.integrationsAvailable != false)
    }
}
