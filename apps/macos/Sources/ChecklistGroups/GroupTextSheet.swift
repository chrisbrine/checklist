import ChecklistOwner
import ChecklistStyle
import SwiftUI

package struct GroupTextSheet: View {
    let kind: ChecklistGroupKind
    let group: GroupRecord?
    let location: GroupEditorLocation?
    let onCommitted: (WatchID) -> Void

    @State private var state: GroupMutationState
    @State private var form: GroupTextDraft
    @State private var loaded = false

    package init(kind: ChecklistGroupKind, gateway: GroupGateway, group: GroupRecord?,
                 location: GroupEditorLocation? = nil, onCommitted: @escaping (WatchID) -> Void) {
        self.kind = kind
        self.group = group
        self.location = location
        self.onCommitted = onCommitted
        let subject = kind.rawValue + ":" + (group?.id.id ?? "new")
        _state = State(initialValue: GroupMutationState(using: gateway, feature: "text:" + subject))
        _form = State(initialValue: GroupTextDraft(name: group?.title ?? "", brief: group?.brief ?? "",
                                                   basedOnRevision: group?.revision))
    }

    private var creating: Bool { group == nil }
    private var staleDraft: Bool { group?.revision != form.basedOnRevision }

    package var body: some View {
        GroupDialog(title: (creating ? "New " : "Edit ") + kind.title, running: state.running) {
            fields
            footer
        }
        .task { await restore() }
        .onChange(of: form) { _, draft in
            Task { await preserve(draft) }
        }
    }

    private var fields: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if let location { projectHeader(location) }
            TextField("\(kind.title) name", text: $form.name).textFieldStyle(.roundedBorder)
            TextField(kind == .epic ? "Epic brief" : "Triage purpose", text: $form.brief, axis: .vertical)
                .lineLimit(3...8)
                .textFieldStyle(.roundedBorder)
            if staleDraft, let group { revisionNotice(group) }
        }
        .disabled(!loaded || !state.canSubmit)
    }

    private func projectHeader(_ location: GroupEditorLocation) -> some View {
        HStack {
            Text(location.title).checklistFont(.captionEmphasis)
            if let change = location.change {
                Button("Change project", action: change)
                    .buttonStyle(.link).checklistFont(.caption)
            }
        }
    }

    private func revisionNotice(_ current: GroupRecord) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text("This draft was saved before the latest edit.")
                .checklistFont(.captionEmphasis)
            DisclosureGroup("Current \(kind.title.lowercased()) text") {
                Text(current.title)
                if !current.brief.isEmpty { Text(current.brief).textSelection(.enabled) }
            }
            Button("Keep draft for this revision") { form.basedOnRevision = current.revision }
        }
    }

    private var footer: some View {
        GroupMutationFooter(state: state, action: creating ? "Create \(kind.title)" : "Save changes",
                            valid: loaded && form.isValid && !staleDraft, clearDraft: true,
                            submit: send, onCommitted: onCommitted)
    }

    private func restore() async {
        await state.restore()
        do {
            if let saved = try await state.loadDraft() { form = saved }
            loaded = true
        } catch {
            state.report(error)
        }
    }

    private func preserve(_ draft: GroupTextDraft) async {
        guard loaded, state.canSubmit, draft == form else { return }
        do { try await state.saveDraft(draft) }
        catch { state.report(error) }
    }

    private func send() async -> WatchID? {
        guard loaded, !staleDraft else { return nil }
        let entered = form
        return await state.submit({
            if let group { try GroupCommand.edit(group, content: entered) }
            else { try GroupCommand.create(kind, content: entered) }
        }, draft: entered)
    }
}

package struct GroupEditorLocation {
    package let title: String
    package var change: (() -> Void)?

    package init(title: String, change: (() -> Void)? = nil) {
        (self.title, self.change) = (title, change)
    }
}
