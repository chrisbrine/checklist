import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct ProjectWorkflowPanel: View {
    let access: ProjectPanelAccess
    @State private var draft: ProjectWorkflowDraft
    @State private var preview: ProjectPolicyPreview?
    @State private var reason = ""
    @State private var confirm = false
    @State private var issue: String?

    init(access: ProjectPanelAccess) {
        self.access = access
        _draft = State(initialValue: ProjectWorkflowDraft(access.project["policy"]))
    }

    var body: some View {
        section("Workflow") {
            routing
            gates
            DisclosureGroup("Ticket-type exceptions") {
                ForEach(projectTicketKinds, id: \.self) { kind in
                    ProjectWorkflowKindPanel(kind: kind, draft: $draft)
                        .padding(.vertical, Spacing.small)
                }
            }
            ProjectReviewRequirements(value: Binding(
                get: { draft.policy["review_requirements"] ?? .null },
                set: { draft.policy["review_requirements"] = $0 }
            ))
            previewControls
        }
        .disabled(!access.writable)
        .confirmationDialog("Apply the reviewed workflow change?", isPresented: $confirm) {
            Button("Apply workflow", action: apply)
        }
    }

    private var routing: some View {
        Group {
            ProjectStringPicker(title: "Routing preset", value: Binding(
                get: { draft.policy["routing_preset"]?.string ?? "shared" },
                set: { draft.setPreset($0) }
            ), options: [("Shared work", "shared"), ("Claude coordinates", "claude_coordinates"), ("Codex leads", "codex_led")])
            HStack { ForEach(ProjectWorkflowDraft.providers, id: \.self, content: participation) }
            ProjectRolePickers(draft: $draft, kind: nil)
        }
    }

    private func participation(_ provider: String) -> some View {
        let enabled = draft.enabledProviders.contains(provider)
        return Toggle(provider.capitalized + " participates", isOn: Binding(
            get: { draft.enabledProviders.contains(provider) },
            set: { draft.setProvider(provider, enabled: $0) }
        ))
        .toggleStyle(.checkbox)
        .disabled(enabled && draft.enabledProviders.count == 1)
    }

    private var gates: some View {
        Group {
            ProjectGateToggles(gates: Binding(
                get: { draft.policy["required_gates"] },
                set: { draft.policy["required_gates"] = $0 }
            ))
            Toggle("Allow recorded decisions for human-assigned work", isOn: Binding(
                get: { draft.policy["allow_human_decision_evidence"]?.bool == true },
                set: { draft.policy["allow_human_decision_evidence"] = .boolean($0) }
            ))
            ProjectStringPicker(title: "Passing reviews", value: Binding(
                get: { draft.policy["review_batch_policy"]?.string ?? "complete_passing_independently" },
                set: { draft.policy["review_batch_policy"] = .string($0) }
            ), options: [("Complete passing tickets independently", "complete_passing_independently"),
                         ("Hold passing tickets for the batch", "hold_passing_for_batch")])
        }
    }

    private var previewControls: some View {
        Group {
            ProjectStringPicker(title: "Apply to", value: $draft.mode, options: [
                ("Future attempts", "future_attempts"), ("Active work after a checkpoint", "checkpoint_active")
            ])
            Button("Preview workflow effects", action: propose)
                .disabled(draft.wire == access.project["policy"])
            if let preview, preview.draft == change {
                ProjectPolicyImpact(data: preview.data)
                TextField("Reason for changing workflow", text: $reason).textFieldStyle(.roundedBorder)
                Button("Apply workflow…") { confirm = true }
                    .buttonStyle(.borderedProminent)
                    .disabled(cleanReason.isEmpty || cleanReason.utf8.count > 2000)
            }
            if let issue { Text(issue).foregroundStyle(.secondary) }
        }
    }

    private var cleanReason: String { reason.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var change: ProjectPolicyChange { .init(policy: draft.wire, mode: draft.mode) }

    private func propose() {
        guard access.writable, let client = access.client, let basis = access.reference else { return }
        let draft = change
        let command = draft.propose(basis)
        issue = nil
        access.operation.run(client, start: { channel in try await ProjectStep.send(command, through: channel) }) { data in
            do { preview = try ProjectPolicyPreview(data, draft: draft, basis: basis) }
            catch { issue = WatchIssue(error).title }
        }
    }

    private func apply() {
        guard access.writable, let basis = access.reference, let preview,
              let command = try? preview.apply(basis, reason: cleanReason, current: change) else { return }
        access.submit(command)
    }
}

struct ProjectPolicyImpact: View {
    let data: WatchValue

    var body: some View {
        let affected = data["affected_tasks"].array
        let active = data["active_rounds"].array
        let removals = active.filter { $0["authority_revoked"].bool == true }.count
        Text("\(affected.count) affected tickets · \(active.count) active attempts · \(removals) authority removals")
            .checklistFont(.bodyStrong)
        ForEach(affected, id: \.policyTicketIdentity) { row in
            LabeledContent(row.text("key", "title", "task_id") ?? "Ticket", value:
                gateNames(row["before_gates"]) + " → " + gateNames(row["after_gates"]))
        }
        if let warning = data["warning"].string { Text(warning).foregroundStyle(Color.checklistSecondaryText) }
    }

    private func gateNames(_ rows: WatchValue) -> String {
        let names = rows.array.compactMap(\.string).map { $0.replacingOccurrences(of: "_", with: " ") }
        return names.isEmpty ? "No gates" : names.joined(separator: ", ")
    }
}

private extension WatchValue {
    var policyTicketIdentity: OpaqueID? { self["task_id"].string.opaqueID }
}

struct ProjectRolePickers: View {
    @Binding var draft: ProjectWorkflowDraft
    let kind: String?

    var body: some View {
        ForEach(ProjectWorkflowDraft.roles, id: \.1) { label, role in
            ProjectStringPicker(title: label, value: Binding(
                get: { draft.roleChoice(role, kind: kind) },
                set: { draft.setRole(role, choice: $0, kind: kind) }
            ), options: options)
        }
    }

    private var options: [(String, String)] {
        let inherit = kind == nil ? [] : [("Inherit project", "inherit")]
        return inherit + [("Shared", "shared")] + draft.enabledProviders.map { ($0.capitalized + " only", $0) }
    }
}

struct ProjectGateToggles: View {
    @Binding var gates: WatchValue?

    var body: some View {
        Toggle("Require independent review", isOn: gate("review"))
        Toggle("Require owner approval", isOn: gate("human_approval"))
    }

    private func gate(_ name: String) -> Binding<Bool> {
        Binding(get: { gates?.array.contains(.string(name)) == true }, set: { checked in
            var values = gates?.array ?? []
            values.removeAll { $0 == .string(name) }
            if checked { values.append(.string(name)) }
            gates = .array(values)
        })
    }
}

private struct ProjectWorkflowKindPanel: View {
    let kind: String
    @Binding var draft: ProjectWorkflowDraft

    var body: some View {
        Text(kind.capitalized).checklistFont(.bodyStrong)
        ProjectRolePickers(draft: $draft, kind: kind)
        Toggle("Override completion gates", isOn: overrideGates)
        if fields["required_gates"] != nil { ProjectGateToggles(gates: field("required_gates")) }
        ProjectStringPicker(title: "Human decision evidence", value: decisionEvidence, options: [
            ("Inherit project", "inherit"), ("Allow for human assignments", "allow"), ("Question answers only", "artifact")
        ])
    }

    private var fields: [String: WatchValue] { draft.kindFields(kind) }

    private var overrideGates: Binding<Bool> {
        Binding(get: { fields["required_gates"] != nil }, set: { enabled in
            field("required_gates").wrappedValue = enabled ? (draft.policy["required_gates"] ?? .array([])) : nil
        })
    }

    private func field(_ name: String) -> Binding<WatchValue?> {
        Binding(get: { fields[name] }, set: { value in
            var updated = fields
            updated[name] = value
            draft.setKind(kind, fields: updated)
        })
    }

    private var decisionEvidence: Binding<String> {
        Binding(get: {
            guard let explicit = fields["allow_human_decision_evidence"]?.bool else { return "inherit" }
            return explicit ? "allow" : "artifact"
        }, set: { choice in
            field("allow_human_decision_evidence").wrappedValue = choice == "inherit" ? nil : .boolean(choice == "allow")
        })
    }
}
