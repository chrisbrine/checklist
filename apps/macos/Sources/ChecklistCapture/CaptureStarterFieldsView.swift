import ChecklistStyle
import SwiftUI

struct CaptureStarterFieldsView: View {
    let editor: CaptureEditor

    var body: some View {
        let selected = Binding(get: { editor.kind }, set: { editor.kind = $0 })
        VStack(alignment: .leading, spacing: Spacing.small) {
            Picker("Kind", selection: selected) {
                ForEach(editor.defaults.kinds) { kind in Text(kind.title).tag(kind) }
                if !editor.defaults.kinds.contains(editor.kind) { Text(editor.kind.title + " (Unavailable)").tag(editor.kind) }
            }
            if let hint = editor.defaults.hint(for: editor.kind) {
                Text(hint).checklistFont(.caption).foregroundStyle(.secondary)
            }
            ForEach(editor.kind.fields) { field in
                TextField(field.label, text: binding(field.key), prompt: Text(field.prompt), axis: .vertical)
                    .lineLimit(1...field.lines)
                    .accessibilityIdentifier("starter-" + field.key)
            }
        }
    }

    private func binding(_ key: String) -> Binding<String> {
        Binding {
            editor.draft.starterFields?[key] ?? ""
        } set: { value in
            var fields = editor.draft.starterFields ?? [:]
            fields[key] = value
            editor.draft.starterFields = fields
        }
    }
}
