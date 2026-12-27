import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct ProjectContextPanel: View {
    let access: ProjectPanelAccess
    @State private var draft: ProjectContextDraft
    @State private var available = true

    init(access: ProjectPanelAccess) {
        self.access = access
        _draft = State(initialValue: ProjectContextDraft(access.project))
    }

    var body: some View {
        section("Project context") {
            if available {
                editor
            } else {
                Text("No project context available")
                    .foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    private var editor: some View {
        Group {
            TextField("Project brief", text: $draft.brief, axis: .vertical).lineLimit(3...8)
            decisionsEditor
            Button("Save context", action: save).disabled(command == nil)
        }
        .textFieldStyle(.roundedBorder)
        .disabled(!access.writable)
    }

    private var decisionsEditor: some View {
        DisclosureGroup("Pinned decisions") {
            ForEach($draft.decisions) { $decision in
                ProjectDecisionFields(decision: $decision, remove: remove)
            }
            Button("Add pinned decision") { draft.decisions.append(.init(.null)) }
                .disabled(draft.decisions.count >= 25)
        }
    }

    private var command: ProjectCommand? {
        guard let basis = access.reference else { return nil }
        return draft.command(from: .init(access.project), basis: basis)
    }

    private func remove(_ id: UUID) { draft.decisions.removeAll { $0.id == id } }

    private func save() {
        guard available, access.writable, let command, let client = access.client else { return }
        access.operation.run(client, start: { channel in try await ProjectStep.saveContext(command, through: channel) }) { result in
            if result == .null { available = false }
            else { access.complete(result) }
        }
    }
}

package struct ProjectContextDraft {
    package var brief: String
    package var decisions: [ProjectDecisionDraft]

    package init(_ project: WatchValue) {
        brief = project["brief"].string ?? ""
        decisions = project["pinned_decisions"].array.map(ProjectDecisionDraft.init)
    }

    package func command(from observed: Self, basis: ProjectRevision) -> ProjectCommand? {
        var fields: [String: WatchValue] = [:]
        if brief != observed.brief {
            guard brief.utf8.count <= 65_536 else { return nil }
            fields["brief"] = .string(brief)
        }
        let pins = decisions.map(\.wire)
        if pins != observed.decisions.map(\.wire) {
            guard decisions.count <= 25, decisions.allSatisfy(\.valid) else { return nil }
            fields["pinned_decisions"] = .array(pins)
        }
        guard !fields.isEmpty else { return nil }
        return .bound("project_settings_save", basis, fields)
    }
}

extension ProjectStep {
    static func saveContext(_ command: ProjectCommand, through channel: ProjectSettingsClient) async throws -> Self {
        do { return try await send(command, through: channel) }
        catch ClientError.refused(_, "CONTEXT_CHANGE_UNAVAILABLE") { return .finished(.null) }
        catch let error as ClientError where error.isUnavailableProjection { return .finished(.null) }
    }
}

package struct ProjectDecisionDraft: Identifiable {
    package let id = UUID()
    private let recordID: String?
    private let tagIDs: [WatchValue]
    private let originalKinds: [WatchValue]
    package var body: String
    package var title: String
    package var kinds: Set<String>

    package init(_ row: WatchValue) {
        recordID = row["id"].string
        tagIDs = row["tag_ids"].array
        originalKinds = row["task_kinds"].array
        body = row["body"].string ?? row.string ?? ""
        title = row["title"].string ?? ""
        kinds = Set(originalKinds.compactMap(\.string))
    }

    package var valid: Bool {
        !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
            body.utf8.count <= 4000 && title.utf8.count <= 200
    }

    package var wire: WatchValue {
        let kindsInOrder = kinds == Set(originalKinds.compactMap(\.string))
            ? originalKinds : projectTicketKinds.filter(kinds.contains).map(WatchValue.string)
        var fields: [String: WatchValue] = [
            "body": .string(body), "tag_ids": .array(tagIDs),
            "task_kinds": .array(kindsInOrder)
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
