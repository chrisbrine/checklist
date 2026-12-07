import ChecklistOwner
import ChecklistStyle
import SwiftUI

private let ownerContextSaveAvailable = false

struct ProjectContextPanel: View {
    let access: ProjectPanelAccess
    @State private var brief: String
    @State private var decisions: [ProjectDecisionDraft]

    init(access: ProjectPanelAccess) {
        self.access = access
        _brief = State(initialValue: access.project["brief"].string ?? "")
        _decisions = State(initialValue: access.project["pinned_decisions"].array.map(ProjectDecisionDraft.init))
    }

    var body: some View {
        section("Project context") {
            TextField("Project brief", text: $brief, axis: .vertical)
                .lineLimit(3...8)
            decisionsEditor
            Button("Save context", action: save)
                .disabled(!ownerContextSaveAvailable || decisions.contains(where: { !$0.valid }))
            if !ownerContextSaveAvailable {
                Text("Saving the brief and pinned decisions awaits owner-channel support on the server.")
                    .foregroundStyle(Color.checklistSecondaryText)
            }
        }
        .textFieldStyle(.roundedBorder)
        .disabled(!access.writable)
    }

    private var decisionsEditor: some View {
        DisclosureGroup("Pinned decisions") {
            ForEach($decisions) { $decision in
                ProjectDecisionFields(decision: $decision, remove: remove)
            }
            Button("Add pinned decision") { decisions.append(.init(.null)) }
                .disabled(decisions.count >= 25)
        }
    }

    private func remove(_ id: UUID) { decisions.removeAll { $0.id == id } }

    private func save() {
        guard ownerContextSaveAvailable, access.writable, let basis = access.reference else { return }
        access.submit(.bound("project_settings_save", basis, [
            "brief": .string(brief), "pinned_decisions": .array(decisions.map(\.wire))
        ]))
    }
}

struct ProjectDecisionDraft: Identifiable {
    let id = UUID()
    private let recordID: String?
    private let tagIDs: [WatchValue]
    var body: String
    var title: String
    var kinds: Set<String>

    init(_ row: WatchValue) {
        recordID = row["id"].string
        tagIDs = row["tag_ids"].array
        body = row["body"].string ?? row.string ?? ""
        title = row["title"].string ?? ""
        kinds = Set(row["task_kinds"].array.compactMap(\.string))
    }

    var valid: Bool {
        !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
            body.utf8.count <= 4000 && title.utf8.count <= 200
    }

    var wire: WatchValue {
        var fields: [String: WatchValue] = [
            "body": .string(body), "tag_ids": .array(tagIDs),
            "task_kinds": .array(projectTicketKinds.filter(kinds.contains).map(WatchValue.string))
        ]
        if let recordID { fields["id"] = .string(recordID) }
        if !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { fields["title"] = .string(title) }
        return .object(fields)
    }
}

private struct ProjectDecisionFields: View {
    @Binding var decision: ProjectDecisionDraft
    let remove: (UUID) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            TextField("Title (optional)", text: $decision.title)
            TextField("Decision", text: $decision.body, axis: .vertical).lineLimit(2...5)
            HStack {
                ForEach(projectTicketKinds, id: \.self) { kind in
                    Toggle(kind.capitalized, isOn: included(kind)).toggleStyle(.checkbox)
                }
            }
            if decision.kinds.isEmpty { Text("Applies to all ticket types").foregroundStyle(.secondary) }
            Button("Remove decision", role: .destructive) { remove(decision.id) }
        }
        .checklistCard(padding: Spacing.control)
    }

    private func included(_ kind: String) -> Binding<Bool> {
        Binding(get: { decision.kinds.contains(kind) }, set: { included in
            if included { decision.kinds.insert(kind) } else { decision.kinds.remove(kind) }
        })
    }
}
