import ChecklistIntegrations
import ChecklistStyle
import ChecklistTransport
import SwiftUI

/// Native project settings. The surrounding workspace provides the current owner client and project.
package struct ProjectIntegrationsView: View {
    private let project: IntegrationProjectSummary
    private let refreshID: UUID?
    @State private var store: IntegrationsStore

    package init(project row: WatchValue, client: ChecklistClient, refreshID: UUID?) {
        let project = IntegrationProjectSummary(id: row["id"].string ?? "", name: row["name"].string ?? "Project",
                                                archived: row["archived"].bool == true)
        let store = IntegrationsSettingsTab.makeStore(client: client, projects: [project], namespace: UUID())
        store.detailProjectID = project.id
        self.project = project
        self.refreshID = refreshID
        _store = State(initialValue: store)
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            HStack {
                Label("External sources", systemImage: "puzzlepiece.extension").checklistFont(.sectionTitle)
                Spacer()
                Button("Refresh", action: refresh).disabled(store.loading)
            }
            content
        }
        .checklistCard(padding: Spacing.control)
        .accessibilityIdentifier("project.integrations")
        .task(id: refreshID) { await store.refresh() }
    }

    private func refresh() { Task { await store.refresh() } }

    @ViewBuilder private var content: some View {
        if !store.hasLoaded {
            ProgressView("Loading integrations…").controlSize(.small)
        } else if let message = loadError {
            OwnerIssueBanner(message)
        } else {
            if let message = store.actionError { OwnerIssueBanner(message) }
            if let message = store.uncertainMessage {
                OwnerIssueBanner(message)
                Button("Check receipt", action: checkReceipt)
            }
            IntegrationsLinkedProjectsSection(store: store, project: project)
                .disabled(project.archived)
        }
    }

    private func checkReceipt() { Task { await store.checkUncertainReceipt() } }

    private var loadError: String? {
        if store.accessRefused { return "Access was refused. Reconnect this Mac in Settings." }
        if store.featureUnavailable { return "This server does not support integrations yet." }
        if store.isStale { return "Checklist can’t reach the server. Refresh when it reconnects." }
        if let error = store.sectionErrors[.overview] ?? store.sectionErrors[.providers] { return error }
        return store.hasSuccessfulOverview ? nil : "Could not load accounts. Try refreshing."
    }
}
