import ChecklistOwner
import ChecklistStyle
import ChecklistTicketActions
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import Foundation
import Observation
import SwiftUI

/// Display row for one selectable tag inside the Tags quick panel.
package struct SelectableTagRow: Identifiable, Equatable, Sendable {
    package let id: String
    package let name: String
    package let retired: Bool
}

/// Quick-panel model for Priority (two presses: page trigger -> guarded priority `CommitButton`, rows 81, 83).
@MainActor @Observable
package final class PriorityQuickPanelModel {
    package static let priorityNames = ["urgent", "high", "normal", "low", "none"]

    package let session: EditPanelSession

    package init(session: EditPanelSession) {
        self.session = session
    }

    package var currentPriorityName: String {
        let raw = session.target?.record["priority"].string ?? "normal"
        return TicketPriority(rawValue: raw)?.rawValue ?? "normal"
    }

    package var needsEpic: Bool { session.target?.record["needs_epic"].bool == true }

    package func canSelect(priority rawValue: String) -> Bool {
        guard session.canMutate, !needsEpic, TicketPriority(rawValue: rawValue) != nil else { return false }
        return rawValue != currentPriorityName
    }

    package func load() async {
        await session.load()
    }

    @discardableResult
    package func commitPriority(_ rawValue: String) async -> Bool {
        guard let target = session.target, let next = TicketPriority(rawValue: rawValue) else { return false }
        return await session.submit { try EditCommandContract.priority(target: target, to: next) }
    }
}

/// Two-press native Priority quick panel.
package struct PriorityQuickPanelView: View {
    let model: PriorityQuickPanelModel
    let entry: CommitEntry

    package init(model: PriorityQuickPanelModel, entry: CommitEntry = .page) {
        self.model = model
        self.entry = entry
    }

    package var body: some View {
        SessionQuickPanel(session: model.session, entry: entry, spacing: Spacing.small, load: model.load) {
            if model.needsEpic {
                Text("Choose a primary Epic before changing priority.")
                    .checklistFont(.micro).foregroundStyle(.orange)
            }
            if !model.session.isTrashed { priorityButtons }
        }
    }

    private var priorityButtons: some View {
        ForEach(PriorityQuickPanelModel.priorityNames, id: \.self) { name in
            priorityButton(name)
        }
    }

    private func priorityButton(_ name: String) -> some View {
        let isCurrent = name == model.currentPriorityName
        let label = isCurrent ? "\(name.capitalized) (Current)" : name.capitalized
        return CommitButton(label, key: "quick-priority-\(name)", entry: entry,
                            style: (false, false, model.canSelect(priority: name))) {
            choosePriority(name)
        }
    }

    private func choosePriority(_ name: String) { Task { await model.commitPriority(name) } }
}

/// Quick-panel model for Tags (three presses: page trigger -> toggle tags -> guarded Save tags `CommitButton`, rows 81, 83).
@MainActor @Observable
package final class TagsQuickPanelModel {
    package let session: EditPanelSession
    private var availableTags: [TicketChoice] = []
    package private(set) var selectedTagIDs: [String] = []
    package private(set) var loadingTags = false
    package private(set) var taxonomyIssue: String?

    package init(session: EditPanelSession) {
        self.session = session
    }

    package var needsEpic: Bool { session.target?.record["needs_epic"].bool == true }

    package var tagRows: [SelectableTagRow] {
        availableTags
            .filter { !$0.retired || contains(tagID: $0.selector) }
            .map { SelectableTagRow(id: $0.selector, name: TicketPanelText.plain($0.name), retired: $0.retired) }
    }

    package var hasChanges: Bool {
        let initial = session.target?.record["tag_ids"].array.compactMap(\.string) ?? []
        return initial.map(\.opaqueID) != selectedTagIDs.map(\.opaqueID)
    }

    package var canSave: Bool {
        session.canMutate && !needsEpic && hasChanges && selectedTagIDs.count <= 200
    }

    package func load() async {
        await session.load()
        selectedTagIDs = session.target?.record["tag_ids"].array.compactMap(\.string) ?? []
        await loadTags()
    }

    package func loadTags() async {
        loadingTags = true
        taxonomyIssue = nil
        defer { loadingTags = false }
        do {
            availableTags = try await TicketChoice.readTaxonomy(session.watchID, using: session.client, key: "tags")
        } catch {
            taxonomyIssue = TicketActionIssue.message(error)
        }
    }

    package func contains(tagID: String) -> Bool {
        selectedTagIDs.contains { $0.opaqueID == tagID.opaqueID }
    }

    package func setSelected(tagID: String, on: Bool) {
        if on {
            guard !contains(tagID: tagID), selectedTagIDs.count < 200 else { return }
            selectedTagIDs.append(tagID)
        } else {
            selectedTagIDs.removeAll { $0.opaqueID == tagID.opaqueID }
        }
    }

    @discardableResult
    package func commitTags() async -> Bool {
        guard let target = session.target else { return false }
        let chosen = selectedTagIDs
        return await session.submit { try EditCommandContract.tags(target: target, to: chosen) }
    }
}

/// Three-press native Tags quick panel.
package struct TagsQuickPanelView: View {
    let model: TagsQuickPanelModel
    let entry: CommitEntry

    package init(model: TagsQuickPanelModel, entry: CommitEntry = .page) {
        self.model = model
        self.entry = entry
    }

    package var body: some View {
        SessionQuickPanel(session: model.session, entry: entry, load: model.load) {
            if model.needsEpic {
                Text("Choose a primary Epic before saving tags.")
                    .checklistFont(.micro).foregroundStyle(.orange)
            }
            if !model.session.isTrashed { activeTagControls }
        }
    }

    @ViewBuilder
    private var activeTagControls: some View {
        tagList
        CommitButton("Save tags", key: "quick-save-tags", entry: entry,
                     style: (true, false, model.canSave), action: saveTags)
    }

    @ViewBuilder
    private var tagList: some View {
        if model.loadingTags { ProgressView("Loading tags…").controlSize(.small) }
        if let issue = model.taxonomyIssue {
            Text(verbatim: issue).checklistFont(.micro).foregroundStyle(.orange)
            Button("Retry tags", action: retryTags)
        }
        let rows = model.tagRows
        if !model.loadingTags && rows.isEmpty {
            Text("No tags available in this project.").checklistFont(.micro).foregroundStyle(.secondary)
        }
        ScrollView { tagScrollRows(rows) }.frame(maxHeight: 200)
    }

    private func tagScrollRows(_ rows: [SelectableTagRow]) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            ForEach(rows) { tag in tagToggle(tag) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func tagToggle(_ tag: SelectableTagRow) -> some View {
        Toggle(tag.retired ? "\(tag.name) (retired)" : tag.name, isOn: tagBinding(tag))
    }

    private func tagBinding(_ tag: SelectableTagRow) -> Binding<Bool> {
        Binding(
            get: { model.contains(tagID: tag.id) },
            set: { on in if !on || !tag.retired { model.setSelected(tagID: tag.id, on: on) } }
        )
    }

    private func saveTags() { Task { await model.commitTags() } }
    private func retryTags() { Task { await model.loadTags() } }
}
