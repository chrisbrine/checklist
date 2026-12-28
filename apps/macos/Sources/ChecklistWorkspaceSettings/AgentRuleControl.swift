import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

/// Only the signed app reads the editable rule and recovers the previous command journal.
/// A page request cannot select the new value or confirm the change.
package struct AgentRuleControl: View {
    let project: WatchRow
    let client: ChecklistClient
    let refresh: () -> Void
    @State private var control = AgentRuleController()
    @State private var showingConfirmation = false
    @State private var action: Task<Void, Never>?

    package init(project: WatchRow, client: ChecklistClient, refresh: @escaping () -> Void) {
        self.project = project
        self.client = client
        self.refresh = refresh
    }

    private var archived: Bool { project.value["archived"].bool == true }

    package var body: some View {
        HStack {
            if control.pending != nil { pendingControls }
            else if !archived {
                Button("Change who can edit project rules…", action: prepare)
            }
            if let issue = control.issue {
                Text(issue == .changed ? "The project changed. Check the setting again." : issue.title)
            }
        }
        .disabled(control.busy)
        .padding(Spacing.control)
        .task { await control.restore(client: client, project: project.id) }
        .onChange(of: project.value) { _, _ in stop() }
        .onDisappear { stop() }
        .confirmationDialog("Change who can edit project rules and settings?", isPresented: $showingConfirmation,
                            presenting: control.confirmation) { change in
            Button("Apply project setting") { confirm(change) }
            Button("Cancel", role: .cancel, action: cancelConfirmation)
        } message: { change in
            Text(change.target == .allowed
                 ? "Allow agents to edit rules and settings for \(project.title)?"
                 : "Limit changes to rules and settings for \(project.title) to the owner?")
        }
    }

    private var pendingControls: some View {
        HStack {
            Text("Waiting for the server’s result")
            Button("Check result") { reconcile(retry: false) }
            Button("Retry original") { reconcile(retry: true) }
                .disabled(archived)
        }
    }

    private func prepare() {
        guard !archived, !control.busy, control.pending == nil else { return }
        action = Task { @MainActor in
            await control.prepareChange(client: client, project: project.id, archived: archived)
            if !Task.isCancelled { showingConfirmation = control.confirmation != nil }
        }
    }

    private func confirm(_ change: AgentRuleConfirmation) {
        guard !archived, change.project == project.id, !control.busy else { return }
        action = Task { @MainActor in
            guard control.confirmation == change else { return }
            await control.confirm(client: client, onCommit: refresh)
        }
    }

    private func reconcile(retry: Bool) {
        guard !retry || !archived else { return }
        action = Task { @MainActor in
            await control.reconcile(client: client, retryIfAbsent: retry, onCommit: refresh)
        }
    }

    private func cancelConfirmation() {
        showingConfirmation = false
        control.cancel()
    }

    private func stop() {
        action?.cancel()
        cancelConfirmation()
    }
}
