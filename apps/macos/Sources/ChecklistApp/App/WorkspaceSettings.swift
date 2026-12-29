import ChecklistIntegrationsSettings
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
        let window = runtime.windows.foreground ?? runtime.windows.primary
        let watcher = window.watcher
        VStack(alignment: .leading, spacing: Spacing.none) {
            if modal { modalHeader }
            ApplicationSettingsView(
                context: context(watcher),
                extraGeneral: AnyView(Group {
                    QuickCapturePreferences(controller: runtime.quick)
                    ProviderReadinessSettings(model: watcher)
                }),
                integrations: { client, projects, refreshID, namespace in
                    AnyView(IntegrationsSettingsTab(client: client, projects: projects, refreshID: refreshID, namespace: namespace))
                }
            ) {
                ConnectionView(connection: runtime.connection)
            }
        }
        .defaultAppStorage(.standard)
        .environment(\.administrationPresenter, window.adminPresenter(runtime))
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
            StorageProject(id: $0.id.project, name: $0.title, archived: $0.value["archived"].bool == true)
        }
        return SettingsContext(connection: connection.settingsStatus, projects: projects,
                               alerts: runtime.alertPreferences, actions: .init(refresh: watcher.refresh, alertsChanged: runtime.refreshAlerts))
            .withIntegrations(refreshID: watcher.integrationInvalidationID,
                              available: watcher.integrationsAvailable != false)
    }
}

extension WorkspaceWindowState {
    func adminPresenter(_ runtime: ChecklistRuntime) -> AdministrationPresenter {
        WorkspaceAdministration.presenter(watcher: watcher, preferences: administration,
            events: runtime.connection.desktopEvents, open: runtime.open) { [weak self] project, round in
                self?.sheet = nil
                self?.openRetainedRound(project: project, round: round)
            }
    }
}
