import SwiftUI
#if canImport(ChecklistPreferences)
import ChecklistPreferences
#endif

struct WorkspaceSettings: View {
    let runtime: ChecklistRuntime
    let modal: Bool
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.none) {
            if modal { modalHeader }
            ApplicationSettingsView(context: context, extraGeneral: AnyView(QuickCapturePreferences(controller: runtime.quick))) {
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

    private var context: SettingsContext {
        let connection = runtime.connection
        let watcher = runtime.windows.foreground?.watcher ?? runtime.windows.primary.watcher
        let projects = (watcher.projects.value ?? []).filter { $0.value["archived"].bool != true }
            .map { StorageProject(id: $0.id.project, name: $0.title) }
        return SettingsContext(connection: connection.settingsStatus, projects: projects,
                               alerts: runtime.alertPreferences, actions: .init(open: runtime.open,
                                   refresh: watcher.refresh, alertsChanged: runtime.refreshAlerts))
    }
}
