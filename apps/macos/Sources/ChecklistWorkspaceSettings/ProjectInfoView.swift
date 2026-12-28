import ChecklistEvidence
import ChecklistProjectSettings
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct ProjectInfoView: View {
    let project: WatchRow?
    let id: WatchID
    let detail: WatchDetail
    let client: ChecklistClient?
    let connected: Bool
    let refresh: () -> Void
    var projectStorage: (() -> AnyView)?
    @State private var sheet: WorkspaceSettingsTarget?
    @State private var opening: Task<Void, Never>?
    @State private var openIssue: WatchIssue?
    @FocusState private var settingsFocused: Bool

    package typealias Host = (client: ChecklistClient?, connected: Bool, refresh: () -> Void)

    package init(
        project: WatchRow?, id: WatchID, detail: WatchDetail,
        host: Host,
        projectStorage: (() -> AnyView)? = nil
    ) {
        self.project = project; self.id = id; self.detail = detail
        (self.client, self.connected, self.refresh) = host
        self.projectStorage = projectStorage
    }

    package var body: some View {
        info
            .sheet(item: $sheet, onDismiss: { settingsFocused = true }, content: settingsSheet)
            .onChange(of: project?.id) { _, _ in closeSettings() }
            .onChange(of: client.map(ObjectIdentifier.init)) { _, _ in closeSettings() }
            .onChange(of: connected) { _, _ in closeSettings() }
            .onDisappear { closeSettings() }
    }

    private var info: some View {
        VStack(alignment: .leading, spacing: 18) {
            if let project, project.id == id {
                HStack {
                    RemoteProjectIcon(project: project)
                    heading(project.title)
                }
                settingsButton(project)
                facts(project.value, fields: ["id", "key_prefix", "workspace_label", "archived", "brief", "revision", "origin"])
            } else { heading("Project info") }
            facts(detail.primary, fields: ["settings_revision", "policy_revision", "updated_by", "updated_at"])
            if let policy = detail.sections["Effective rules"] { effectiveRules(policy) }
            if let taxonomy = detail.sections["Taxonomy"] { taxonomySection(taxonomy) }
            if let retention = retentionRecord {
                section("Retention") {
                    facts(retention, fields: ["enabled", "closed_days", "interval_days", "action", "mode", "origin"])
                }
            }
            ForEach(detail.issues.keys.sorted(), id: \.self) { key in
                if let issue = detail.issues[key] { LabeledContent(key, value: issue.title) }
            }
            ruleEditor
        }
    }

    @ViewBuilder private var ruleEditor: some View {
        if let project, project.id == id, let client, let current = AgentRule(detail.primary),
           detail.primary["id"].string.opaqueID == id.project.opaqueID {
            RuleEditor(project: project, observed: detail.primary, current: current,
                       client: client, connected: connected, refresh: refresh)
                .id(id)
                .id(ObjectIdentifier(client))
        }
    }

    @ViewBuilder private func settingsSheet(_ target: WorkspaceSettingsTarget) -> some View {
        if target.id == id, project?.id == id, connected, let client {
            ProjectSettingsSheet(project: target.row.value, client: client, refresh: refresh) {
                if let projectStorage { projectStorage() }
                else { Text("Project storage is unavailable.").foregroundStyle(.secondary) }
            }
        }
    }

    private func closeSettings() {
        opening?.cancel()
        opening = nil
        sheet = nil
        openIssue = nil
    }

    private var retentionRecord: WatchValue? {
        guard let project else { return nil }
        return ["ticket_cleanup", "retention"].compactMap {
            project.value[$0].fields.isEmpty ? nil : project.value[$0]
        }.first
    }

    @ViewBuilder private func settingsButton(_ project: WatchRow) -> some View {
        Button("Project settings…") {
            guard let client, opening == nil, let target = WorkspaceSettingsHandoff.resolve(
                projectID: id.project, visibleProjects: [project], connected: connected
            ) else { return }
            openIssue = nil
            opening = Task { await open(target, using: client) }
        }
        .disabled(!connected || client == nil || opening != nil)
        .focused($settingsFocused)
        if let openIssue {
            Text(openIssue == .changed ? "The project changed. Refresh to open its settings." : openIssue.title)
        }
    }

    private func open(_ target: WorkspaceSettingsTarget, using client: ChecklistClient) async {
        defer { if !Task.isCancelled { opening = nil } }
        do {
            let live = try await target.refreshed(using: client)
            try Task.checkCancellation()
            sheet = live
        } catch {
            if !Task.isCancelled { openIssue = WatchIssue(error) }
        }
    }

    private func taxonomySection(_ taxonomy: WatchValue) -> some View {
        section("Taxonomy") {
            facts(taxonomy, fields: ["revision", "origin", "author"])
            facts("Statuses", rows: taxonomy["statuses"].array, fields: ["name", "category", "retired", "revision", "origin"])
            facts("Tags", rows: taxonomy["tags"].array, fields: ["name", "retired", "revision", "origin"])
        }
    }

    private func effectiveRules(_ policy: WatchValue) -> some View {
        section("Effective rules") {
            facts(policy, fields: ["revision", "origin", "author", "created_at"])
            let rules = policy["policy"]
            facts(rules, fields: ["routing_preset", "review_batch_policy", "release_set_holds",
                                  "allow_human_decision_evidence", "agent_rule_changes", "reason", "origin"])
            if let gates = list(rules["required_gates"]) { LabeledContent("Required gates", value: gates) }
            if let providers = list(rules["allowed_providers"]) { LabeledContent("Providers", value: providers) }
            ForEach(["coordinator", "implementer", "reviewer"], id: \.self) { role in
                let routing = rules["roles"][role]
                if let providers = list(routing["providers"]) {
                    LabeledContent(label(role), value: providers)
                } else if let provider = routing.text("preferred_provider") {
                    LabeledContent(label(role), value: provider)
                }
            }
            facts("Ticket type overrides", rows: rules["task_kind_overrides"].array,
                  fields: ["kind", "review_batch_policy", "reason", "origin"])
        }
    }

    private func list(_ value: WatchValue) -> String? {
        let values = value.array.compactMap(\.display)
        return values.isEmpty ? nil : values.joined(separator: ", ")
    }
}

private struct RuleEditor: View {
    let project: WatchRow
    let observed: WatchValue
    let current: AgentRule
    let client: ChecklistClient
    let connected: Bool
    let refresh: () -> Void
    @State private var control = AgentRuleController()
    @State private var showingConfirmation = false
    @State private var action: Task<Void, Never>?

    private var archived: Bool { project.value["archived"].bool == true }

    private var unlocked: Bool {
        WorkspaceSettingsHandoff.allowsRuleEdit(rule: current, connected: connected, hasClient: true, archived: archived)
            && !control.busy && control.pending == nil
    }

    var body: some View {
        section("Project settings") {
            Toggle("Agents may change this project’s rules and settings", isOn: Binding(
                get: { (control.choice ?? current) == .allowed },
                set: { control.select($0 ? .allowed : .ownerOnly, current: current) }))
                .disabled(!unlocked)
            Button("Apply", action: prepare)
                .disabled(!unlocked || control.choice == nil || control.choice == current)
            if control.pending != nil { pendingControls }
            if let issue = control.issue {
                Text(issue == .changed ? "The project changed. Refresh and confirm again." : issue.title)
            }
        }
        .task(id: connected) {
            if connected { await control.restore(client: client, project: project.id) }
        }
        .onChange(of: observed) { _, _ in cancelConfirmation() }
        .onChange(of: archived) { _, _ in stop() }
        .onChange(of: connected) { _, _ in stop() }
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
        .disabled(!connected || control.busy)
    }

    private func prepare() {
        guard unlocked else { return }
        action = Task { @MainActor in
            await control.beginConfirmation(client: client, project: project.id, observed: observed)
            if !Task.isCancelled { showingConfirmation = control.confirmation != nil }
        }
    }

    private func confirm(_ change: AgentRuleConfirmation) {
        guard unlocked, change.project == project.id, change.observed == observed else { return }
        action = Task { @MainActor in
            guard control.confirmation == change else { return }
            await control.confirm(client: client, onCommit: refresh)
        }
    }

    private func reconcile(retry: Bool) {
        guard connected, !retry || !archived else { return }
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
