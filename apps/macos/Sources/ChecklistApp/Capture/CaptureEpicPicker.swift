import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

struct CaptureEpicPicker: View {
    let editor: CaptureEditor

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            picker
            controls
            if editor.draft.epicDraft != nil { createForm }
        }
    }

    private var picker: some View {
        let selection = Binding(get: { editor.draft.epic.opaqueID }, set: { editor.draft.epic = $0.rawValue })
        return Picker("Epic", selection: selection) {
            Text("Choose an Epic").tag("".opaqueID)
            if missingSelection { Text("Saved Epic").tag(editor.draft.epic.opaqueID) }
            ForEach(editor.epics, id: \.identity) { epic in Text(epic.title).tag(epic.id.opaqueID) }
        }
        .disabled(editor.draft.epicDraft?.pending == true)
    }

    private var missingSelection: Bool {
        !editor.draft.epic.isEmpty && !editor.epics.contains { $0.id.opaqueID == editor.draft.epic.opaqueID }
    }

    private var controls: some View {
        HStack {
            if editor.reading { ProgressView().controlSize(.small) }
            if let cursor = editor.cursor { Button("More Epics") { read(cursor) } }
            if !editor.draft.project.isEmpty && !editor.reading && editor.epics.isEmpty {
                Button("Refresh Epics") { read(nil) }
            }
            if canCreate {
                Button("New Epic", systemImage: "plus") { editor.draft.epicDraft = .init() }
            }
        }
        .buttonStyle(.borderless)
        .checklistFont(.caption)
    }

    private var canCreate: Bool {
        !editor.draft.project.isEmpty && editor.draft.epicDraft == nil &&
            !editor.draft.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private func read(_ cursor: String?) {
        let project = editor.draft.project
        Task { await editor.readEpics(project: project, cursor: cursor) }
    }

    private var createForm: some View {
        let pending = editor.draft.epicDraft?.pending == true
        let name = Binding(get: { editor.draft.epicDraft?.name ?? "" }, set: { editor.draft.epicDraft?.name = $0 })
        return HStack {
            TextField("Epic name", text: name).disabled(pending)
            let canCreateEpic = !name.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            CommitButton(pending ? "Check Epic Creation" : "Create Epic", key: "create-epic",
                         style: (false, false, canCreateEpic)) { Task { await editor.createEpic() } }
            if !pending { Button("Cancel") { editor.draft.epicDraft = nil } }
        }
    }
}

private extension CaptureEpic {
    var identity: OpaqueID { id.opaqueID }
}
