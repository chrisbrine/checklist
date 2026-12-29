import ChecklistIntegrations
import ChecklistPreferences
import ChecklistStyle
import ChecklistTransport
import SwiftUI

/// Settings → Integrations host view binding `IntegrationsStore` to `ChecklistClient` with lazy per-project Epic loading.
package struct IntegrationsSettingsTab: View {
    let client: ChecklistClient
    let projects: [StorageProject]
    let refreshID: UUID?
    let namespace: UUID
    @StateObject private var storeState: RetainedState<IntegrationsStore>

    private var store: IntegrationsStore { storeState.value }

    package init(client: ChecklistClient, projects: [StorageProject], refreshID: UUID?, namespace: UUID) {
        self.client = client
        self.projects = projects
        self.refreshID = refreshID
        self.namespace = namespace
        _storeState = StateObject(wrappedValue: RetainedState(Self.makeStore(client: client, projects: Self.mapProjects(projects), namespace: namespace)))
    }

    static func makeStore(client: ChecklistClient, projects: [IntegrationProjectSummary], namespace: UUID) -> IntegrationsStore {
        let created = IntegrationsStore(
            client: IntegrationsClientAdapter.makeClient(client: client, namespace: namespace),
            projects: projects,
            loadProjectEpics: { projectID in
                await IntegrationsProjectEpicLoader.loadEpics(client: client, projectID: projectID, namespace: namespace)
            }
        )
        created.loadProjectGitRemotes = { projectID in
            await IntegrationsWorkspaceRemotesLoader.loadRemotes(client: client, projectID: projectID, namespace: namespace)
        }
        return created
    }

    package var body: some View {
        IntegrationsSettingsView(store: store, refreshID: refreshID)
            .onChange(of: projects) { _, updated in
                let existingEpics = Dictionary(uniqueKeysWithValues: store.projects.map { ($0.id, $0.epics) })
                store.projects = Self.mapProjects(updated, preservingEpics: existingEpics)
            }
    }

    static func mapProjects(
        _ projects: [StorageProject],
        preservingEpics existing: [String: [IntegrationEpicSummary]] = [:]
    ) -> [IntegrationProjectSummary] {
        projects.map {
            IntegrationProjectSummary(id: $0.id, name: $0.name, archived: $0.archived, epics: existing[$0.id] ?? [])
        }
    }
}
