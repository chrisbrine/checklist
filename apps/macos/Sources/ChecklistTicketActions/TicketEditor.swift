import ChecklistOwner
import ChecklistStyle
import ChecklistTrustedControls
import SwiftUI

package enum TicketEditFocus: Hashable, Sendable {
    case title, brief, acceptance
}

package struct TicketEditor: View {
    let context: TicketFormContext
    let focus: TicketEditFocus?
    let entry: CommitEntry
    @State private var draft: TicketEditDraft?
    @State private var tags: [TicketChoice] = []
    @State private var readIssue: String?
    @State private var journal = TicketDraftJournal()
    @FocusState private var activeField: TicketEditFocus?

    package init(context: TicketFormContext, focus: TicketEditFocus? = nil, entry: CommitEntry = .native) {
        self.context = context
        self.focus = focus
        self.entry = entry
    }

    package var body: some View {
        TicketSheetFrame(title: "Edit ticket", context: context) {
            if let value = draft {
                fields(Binding(get: { draft ?? value }, set: { draft = $0 }))
            } else if readIssue == nil {
                ProgressView("Reading ticket draft…").controlSize(.small)
            }
            if let issue = journal.issue ?? readIssue {
                Text(issue).foregroundStyle(.orange).checklistFont(.micro)
            }
        }
        .task(id: context.target.id) { await restore() }
        .onChange(of: draft) { prior, latest in stage(prior: prior, latest: latest) }
    }

    private func fields(_ draft: Binding<TicketEditDraft>) -> some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            if draft.wrappedValue.revision != context.target.revision { staleDraft(draft.wrappedValue) }
            TextField("Title", text: draft.content.title).focused($activeField, equals: .title)
            TextField("Brief & expected outcome", text: draft.content.brief, axis: .vertical)
                .lineLimit(5...14).focused($activeField, equals: .brief)
            priority(draft.content.priority)
            acceptance(draft.content.acceptance)
            tagPicker(draft.content.tags)
            if needsEpic {
                Text("Choose a primary Epic in the ticket details before saving. Your edit draft is kept.")
                    .checklistFont(.micro).foregroundStyle(.orange)
            }
            CommitButton("Save ticket changes", key: "save-ticket", entry: entry,
                         style: (true, false, canSubmit(draft.wrappedValue))) { submit(draft.wrappedValue) }
        }
        .disabled(context.session.blocked || journal.submitting)
    }

    private func priority(_ value: Binding<TicketPriority>) -> some View {
        Picker("Priority", selection: value) {
            ForEach(TicketPriority.allCases) { priority in
                Text(priority.rawValue.capitalized).tag(priority)
            }
        }
    }

    private func acceptance(_ items: Binding<[TicketCriterion]>) -> some View {
        let firstID = items.wrappedValue.first?.id
        return section("Acceptance") {
            ForEach(items) { item in criterion(item, isFirst: item.wrappedValue.id == firstID, from: items) }
            addAcceptanceButton(items)
        }
    }

    @ViewBuilder
    private func addAcceptanceButton(_ items: Binding<[TicketCriterion]>) -> some View {
        let button = Button("Add acceptance item", systemImage: "plus") {
            items.wrappedValue.append(TicketCriterion())
        }.disabled(items.wrappedValue.count >= 100)
        if items.wrappedValue.isEmpty {
            button.focused($activeField, equals: .acceptance)
        } else {
            button
        }
    }

    private func criterion(_ value: Binding<TicketCriterion>, isFirst: Bool, from items: Binding<[TicketCriterion]>) -> some View {
        HStack {
            criterionField(value.text, isFirst: isFirst)
            Button("Remove item", systemImage: "minus.circle") { remove(value.wrappedValue.id, from: items) }
                .labelStyle(.iconOnly).buttonStyle(.borderless)
        }
    }

    @ViewBuilder
    private func criterionField(_ text: Binding<String>, isFirst: Bool) -> some View {
        if isFirst {
            TextField("Acceptance item", text: text, axis: .vertical).focused($activeField, equals: .acceptance)
        } else {
            TextField("Acceptance item", text: text, axis: .vertical)
        }
    }

    private func remove(_ id: UUID, from items: Binding<[TicketCriterion]>) {
        items.wrappedValue.removeAll { $0.id == id }
    }

    private func tagPicker(_ selected: Binding<[String]>) -> some View {
        let selectedIDs = Set(selected.wrappedValue.map(\.opaqueID))
        return section("Tags") {
            if tags.isEmpty {
                Text("Tag choices are unavailable. Existing tags will be kept.").foregroundStyle(.secondary)
                Button("Read tags", action: retryTags)
            }
            ForEach(tags.filter { !$0.retired || selectedIDs.contains($0.id) }) { tag in
                tagToggle(tag, selected: selected, contains: selectedIDs.contains(tag.id))
            }
        }.checklistFont(.micro)
    }

    private func retryTags() { Task { await readTags() } }

    private func tagToggle(_ tag: TicketChoice, selected: Binding<[String]>, contains: Bool) -> some View {
        Toggle(tag.retired ? tag.name + " (retired)" : tag.name,
               isOn: Binding(get: { contains }, set: { toggle(tag, selected: selected, on: $0) }))
    }

    private func toggle(_ tag: TicketChoice, selected: Binding<[String]>, on: Bool) {
        if on, !tag.retired, selected.wrappedValue.count < 200 { selected.wrappedValue.append(tag.selector) }
        if !on { selected.wrappedValue.removeAll { $0.opaqueID == tag.id } }
    }

    private func staleDraft(_ value: TicketEditDraft) -> some View {
        section("Review the current ticket") {
            Text("The ticket changed after this draft began. Review its current fields before keeping your edits.")
                .foregroundStyle(.orange)
            let current = TicketEditSnapshot(context.target.record)
            LabeledContent("Current title", value: current.title)
            LabeledContent("Current priority", value: current.priority.rawValue.capitalized)
            DisclosureGroup("Current brief, acceptance and tags") { currentFields(current) }
            Button("Keep my edits on the current revision") { rebase(value) }
                .disabled(!context.canWrite)
        }.checklistFont(.micro)
    }

    private func currentFields(_ value: TicketEditSnapshot) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(value.brief).textSelection(.enabled)
            ForEach(value.acceptance) { item in Text(item.text).textSelection(.enabled) }
            Text(value.tags.map { tag in tags.first { $0.id == tag.opaqueID }?.name ?? tag }.joined(separator: ", "))
        }
    }

    private func rebase(_ value: TicketEditDraft) {
        do { draft = try value.rebased(on: context.target) }
        catch { context.session.display(error) }
    }

    private func canSubmit(_ draft: TicketEditDraft) -> Bool {
        context.canWrite && !needsEpic && draft.revision == context.target.revision
            && draft.content.valid && !draft.patch.isEmpty
    }

    private var needsEpic: Bool { context.target.record["needs_epic"].bool == true }

    private func restore() async {
        do {
            let loaded = try await context.channel.readDraft(TicketEditDraft.self, form: .edit)
            guard !Task.isCancelled else { return }
            if let loaded, loaded.revision.id == context.target.id { draft = loaded }
            else { draft = try TicketEditDraft(context.target) }
            if let focus { activeField = focus }
        } catch {
            if !Task.isCancelled { readIssue = TicketActionIssue.message(error) }
        }
        await readTags()
    }

    private func readTags() async {
        do {
            let result = try await TicketChoice.readTaxonomy(context.target.id, using: context.client, key: "tags")
            if !Task.isCancelled { tags = result }
        } catch {
            if !Task.isCancelled { readIssue = TicketActionIssue.message(error) }
        }
    }

    private func stage(prior: TicketEditDraft?, latest: TicketEditDraft?) {
        guard prior != nil, let latest else { return }
        journal.stage(latest, form: .edit, context: context)
    }

    private func submit(_ value: TicketEditDraft) {
        guard canSubmit(value) else { return }
        journal.submit(value, form: .edit, context: context) { try value.command() }
    }
}
