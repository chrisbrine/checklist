import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

package struct TicketRelationSheet: View {
    let context: TicketFormContext
    let open: (WatchID) -> Void
    let entry: CommitEntry

    package init(context: TicketFormContext, open: @escaping (WatchID) -> Void, entry: CommitEntry = .native) {
        self.context = context
        self.open = open
        self.entry = entry
    }

    @State private var selection: WatchID?
    @State private var kind = TicketRelationKind.related
    @State private var required = true
    @State private var removal: TicketRelationRemoval?
    @State private var showRemoval = false
    @State private var loadingRemoval = false
    @State private var fallback: WatchValue?
    @State private var relationIssue: String?

    private var target: TicketActionTarget { context.target }
    private var relationResult: WatchValue { target.relations == .null ? fallback ?? .null : target.relations }
    private var relations: [TicketRelation] {
        relationResult["relations"].array.compactMap { TicketRelation($0, visible: target.id) }
    }
    private var aliases: [String] {
        relationResult["aliases"].array.compactMap { alias in
            guard alias["project_id"].string.opaqueID == target.id.project.opaqueID,
                  alias["task_id"].string.opaqueID == target.id.id.opaqueID,
                  let value = alias["alias"].textValue, let namespace = alias["namespace"].textValue,
                  namespace != "duplicate_redirect" else { return nil }
            return namespace + " · " + value
        }
    }

    private var nativeRemovalDialog: Binding<Bool> {
        Binding(get: { entry == .native && showRemoval }, set: { showRemoval = $0 })
    }

    package var body: some View {
        TicketSheetFrame(title: "Related tickets", context: context) {
            VStack(alignment: .leading, spacing: Spacing.group) {
                currentRelations
                if entry == .page, showRemoval, let pendingRemoval = removal {
                    guardedRemovalConfirmation(pendingRemoval)
                }
                linkForm
            }
        }
        .confirmationDialog("Remove this relation?", isPresented: nativeRemovalDialog, presenting: removal) { value in
            Button("Remove relation", role: .destructive) {
                context.run { try value.relation.removal(source: value.revision) }
            }
        } message: { _ in
            Text("Checklist retains its history. Removing a duplicate link does not reopen the duplicate.")
        }
        .task(id: target.id) {
            if target.relations == .null { await readRelations() }
        }
    }

    private var currentRelations: some View {
        section("Current relations") {
            if let relationIssue {
                Text(relationIssue).checklistFont(.micro).foregroundStyle(.orange)
                Button("Retry relations", action: retryRelations)
            } else if relationResult == .null { ProgressView().controlSize(.small) }
            else if relations.isEmpty && aliases.isEmpty { Text("No current relations.").foregroundStyle(.secondary) }
            ForEach(relations) { relation in relationRow(relation) }
            ForEach(Array(aliases.enumerated()), id: \.offset) { _, alias in
                LabeledContent("Source alias", value: alias).checklistFont(.micro).textSelection(.enabled)
            }
        }
    }

    private func retryRelations() { Task { await readRelations() } }

    private func readRelations() async {
        relationIssue = nil
        let id = target.id
        do {
            let data = try await context.client.ownerRead(ticketProjectPath(id) + ["tickets", id.id, "relations"],
                                                          project: id.project)
            _ = try data.requireArray("relations")
            if !Task.isCancelled { fallback = data }
        } catch {
            if !Task.isCancelled { relationIssue = TicketActionIssue.message(error) }
        }
    }

    private func relationRow(_ relation: TicketRelation) -> some View {
        let prerequisite = target.record["prerequisites"].array.first {
            $0["relation_id"].string.opaqueID == relation.id
        }
        return HStack(alignment: .top, spacing: Spacing.control) {
            relationDetails(relation, prerequisite: prerequisite)
            Spacer()
            Button("Remove relation", systemImage: "minus.circle") {
                Task { await prepareRemoval(relation) }
            }
            .labelStyle(.iconOnly).buttonStyle(.borderless)
            .disabled(!context.canWrite || loadingRemoval)
        }
    }

    private func relationDetails(_ relation: TicketRelation, prerequisite: WatchValue?) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(relation.kind.label(outgoing: relation.outgoing))
                .checklistFont(.micro).foregroundStyle(.secondary)
            if let other = relation.other {
                let label = prerequisite?.text("key", "title") ?? relation.reference ?? other.id
                Button(label) { open(other) }.buttonStyle(.link)
            } else {
                Text(relation.reference ?? "Unresolved ticket reference")
            }
            if relation.kind == .dependency, relation.outgoing {
                Text(prerequisiteMessage(prerequisite, relation: relation)).checklistFont(.micro)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private func prerequisiteMessage(_ prerequisite: WatchValue?, relation: TicketRelation) -> String {
        if !relation.required { return "Ordering only" }
        if prerequisite?["satisfied"].bool == true { return "Required · Satisfied" }
        if let reason = prerequisite?.text("reason") { return "Required · " + reason }
        return "Required"
    }

    private var linkForm: some View {
        section("Add relation") {
            TicketRelationPicker(context: context, selection: $selection)
            Picker("Relation", selection: $kind) {
                ForEach(TicketRelationKind.allCases) { item in Text(item.label(outgoing: true)).tag(item) }
            }
            if kind == .dependency { Toggle("Required before pickup, claim and completion", isOn: $required) }
            if kind == .duplicate {
                Text("This preserves the selected ticket as a duplicate and directs users to the canonical ticket.")
                    .foregroundStyle(.secondary)
            }
            let canAdd = context.canWrite && selection != nil && !(kind == .duplicate && target.locked)
            CommitButton("Add relation", key: "add-relation", entry: entry,
                         style: (true, false, canAdd), action: add)
        }
    }

    private func guardedRemovalConfirmation(_ value: TicketRelationRemoval) -> some View {
        section("Remove this relation?") {
            Text("Checklist retains its history. Removing a duplicate link does not reopen the duplicate.")
                .checklistFont(.micro).foregroundStyle(.secondary)
            removalButtons(value)
        }
    }

    private func removalButtons(_ value: TicketRelationRemoval) -> some View {
        HStack(spacing: Spacing.control) {
            CommitButton("Remove relation", key: "remove-relation", entry: entry,
                         style: (false, true, context.canWrite)) { commitRemoval(value) }
            Button("Cancel", action: cancelRemoval)
        }
    }

    private func commitRemoval(_ value: TicketRelationRemoval) {
        showRemoval = false
        context.run { try value.relation.removal(source: value.revision) }
    }

    private func cancelRemoval() {
        showRemoval = false
        removal = nil
    }

    private func add() {
        guard let selection else { return }
        context.run { try kind.link(from: target, to: selection, required: required) }
    }

    private func prepareRemoval(_ relation: TicketRelation) async {
        guard context.canWrite, !loadingRemoval else { return }
        loadingRemoval = true
        defer { loadingRemoval = false }
        do {
            let source = relation.outgoing ? target : try await TicketRevision.fetch(relation.source, using: context.client)
            guard let revision = source.revision, !Task.isCancelled, await context.channel.active() else {
                throw TicketActionIssue.stale
            }
            removal = TicketRelationRemoval(relation: relation, revision: revision)
            showRemoval = true
        } catch {
            if !Task.isCancelled { context.session.display(error) }
        }
    }
}
