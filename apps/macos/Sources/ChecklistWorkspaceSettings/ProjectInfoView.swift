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
    @State private var choice: AgentRule?
    @State private var confirm = false
    @State private var issue: WatchIssue?
    @State private var saving = false

    package init(
        project: WatchRow?,
        id: WatchID,
        detail: WatchDetail,
        host: (client: ChecklistClient?, connected: Bool, refresh: () -> Void),
        projectStorage: (() -> AnyView)? = nil
    ) {
        self.project = project
        self.id = id
        self.detail = detail
        (self.client, self.connected, self.refresh) = host
        self.projectStorage = projectStorage
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            heading(project?.title ?? "Project info")
            if let project {
                settingsButton(project)
                facts(project.value, fields: ["id", "key_prefix", "workspace_label", "archived", "brief", "revision", "origin"])
            }
            facts(detail.primary, fields: ["settings_revision", "policy_revision", "updated_by", "updated_at"])
            if let policy = detail.sections["Effective rules"] {
                effectiveRules(policy)
            }
            if let taxonomy = detail.sections["Taxonomy"] {
                section("Taxonomy") {
                    facts(taxonomy, fields: ["revision", "origin", "author"])
                    facts("Statuses", rows: taxonomy["statuses"].array, fields: ["name", "category", "retired", "revision", "origin"])
                    facts("Tags", rows: taxonomy["tags"].array, fields: ["name", "retired", "revision", "origin"])
                }
            }
            if let project, let retention = ["ticket_cleanup", "retention"].compactMap({
                project.value[$0].fields.isEmpty ? nil : project.value[$0]
            }).first {
                section("Retention") {
                    facts(retention, fields: ["enabled", "closed_days", "interval_days", "action", "mode", "origin"])
                }
            }
            ForEach(detail.issues.keys.sorted(), id: \.self) { key in
                if let issue = detail.issues[key] { LabeledContent(key, value: issue.title) }
            }
            if let current = AgentRule(detail.primary) {
                projectSettings(current)
            }
        }
        .onChange(of: detail.primary["revision"].integer) { _, _ in choice = nil; confirm = false }
        .confirmationDialog("Change who can edit project rules and settings?", isPresented: $confirm) {
            Button("Apply project setting", action: apply)
        }
    }

    private func settingsButton(_ project: WatchRow) -> some View {
        OwnerProjectSettingsButton(project: project.value, client: connected ? client : nil, refresh: refresh) {
            if let projectStorage {
                projectStorage()
            } else {
                Text("Project storage is unavailable.").foregroundStyle(.secondary)
            }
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

    private func projectSettings(_ current: AgentRule) -> some View {
        let editable = WorkspaceSettingsHandoff.allowsRuleEdit(rule: current, connected: connected, hasClient: client != nil)
        return section("Project settings") {
            Toggle("Agents may change this project’s rules and settings", isOn: Binding(
                get: { (choice ?? current) == .allowed },
                set: { choice = $0 ? .allowed : .ownerOnly }))
                .disabled(!editable || saving)
            Button("Apply") { confirm = true }
                .disabled(!editable || saving || choice == nil || choice == current)
            if let issue { Text(issue.title).foregroundStyle(.secondary) }
        }
    }

    private func apply() {
        guard let client, let choice, connected, !saving else { return }
        saving = true
        issue = nil
        Task { @MainActor in
            defer { saving = false }
            do {
                try await choice.save(client, project: id, observed: detail.primary)
                self.choice = nil
                refresh()
            } catch { issue = WatchIssue(error) }
        }
    }

    private func list(_ value: WatchValue) -> String? {
        let values = value.array.compactMap(\.display)
        return values.isEmpty ? nil : values.joined(separator: ", ")
    }
}
