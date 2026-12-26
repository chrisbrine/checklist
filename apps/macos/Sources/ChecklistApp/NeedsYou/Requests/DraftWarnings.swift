import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct DraftWarnings: View {
    let desk: RequestDesk
    @State private var saving = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let problem = desk.problem {
                OwnerIssueBanner(problem)
                recovery
            } else if saving { Text("Saving…") }
            ForEach(desk.projection.fields.keys.sorted(by: { $0.rawValue < $1.rawValue }), id: \.self) { key in
                if let field = desk.projection.fields[key] { conflicts(key, field) }
            }
        }
        .task(id: desk.state) {
            saving = false
            guard desk.state == .held else { return }
            try? await Task.sleep(for: .seconds(1))
            if !Task.isCancelled { saving = true }
        }
        .onChange(of: desk.problem) { _, message in
            if let message { AccessibilityNotification.Announcement(message).post() }
        }
    }

    private var recovery: some View {
        HStack {
            Button("Copy my text") { copyText() }
            Button("Try again") { Task { try? await desk.flush() } }
        }
    }

    @ViewBuilder private func conflicts(_ key: OpaqueID, _ field: DraftField) -> some View {
        if let text = field.second {
            Text(verbatim: "Also written in another window: “\(text)”").textSelection(.enabled)
            HStack {
                Button("Use this") { desk.resolve(key.rawValue, seen: field.version, useSecond: true) }
                Button("Remove") { desk.resolve(key.rawValue, seen: field.version, useSecond: false) }
            }
        }
        ForEach(Array(field.beside.enumerated()), id: \.offset) { index, name in
            Text(verbatim: "Not added, because the list changed: “\(name)”")
            HStack {
                Button("Use it here") { desk.resolveFile(index, field: key, use: true) }
                Button("Remove") { desk.resolveFile(index, field: key, use: false) }
            }
        }
    }

    private func copyText() {
        let draft = desk.draft
        let parts = Array(draft.text.values) + Array(draft.fileNotes.values) +
            draft.history.alternatives.values.map(\.text) + [draft.explanation]
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(parts.filter { !$0.isEmpty }.joined(separator: "\n"), forType: .string)
    }
}
