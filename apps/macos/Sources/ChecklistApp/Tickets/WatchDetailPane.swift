import SwiftUI

struct WatchDetailPane: View {
    let model: WatchModel
    let entry: WatchNavigation.Entry
    let focus: FocusState<WatchFocus?>.Binding
    @State private var note: NoteSubject?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.none) {
            header
            Divider()
            if model.status == .stale || model.status == .waitingForReconciliation || model.status == .waitingForUnlock {
                Text(WatchIssue.stale.title).foregroundStyle(Color.checklistSecondaryText).padding(Spacing.control)
            }
            load(model.detail) { detail in
                ScrollView {
                    WatchDetailView(model: model, entry: entry, detail: detail, focus: focus)
                        .padding(Spacing.section)
                }
                .defaultScrollAnchor(.top)
                .id(entry.destination)
            }
        }
        .frame(maxHeight: .infinity, alignment: .topLeading)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: Radius.large))
        .clipShape(RoundedRectangle(cornerRadius: Radius.large))
        .overlay {
            RoundedRectangle(cornerRadius: Radius.large)
                .stroke(.separator.opacity(0.6), lineWidth: 1).allowsHitTesting(false)
        }
        .shadow(color: .black.opacity(0.12), radius: 18, x: -5, y: 3)
        .accessibilityIdentifier("detailOverlay")
        .sheet(item: $note) { subject in
            if let client = model.client, model.status == .current, subject == noteSubject {
                DetailNoteComposer(subject: subject, client: client, didSend: model.refresh)
            }
        }
        .onChange(of: entry.destination) { note = nil }
        .onChange(of: model.status) { if model.status != .current { note = nil } }
    }

    private var header: some View {
        HStack(spacing: Spacing.control) {
            if model.navigation.entries.count > 1 {
                Button("Back", systemImage: "chevron.left", action: model.back)
                    .keyboardShortcut("[", modifiers: .command)
            }
            Spacer()
            if let subject = noteSubject {
                Button("Add note", systemImage: "square.and.pencil") { note = subject }
                    .disabled(model.status != .current)
            }
            Button("Close", systemImage: "xmark", action: model.close)
                .keyboardShortcut(.escape, modifiers: [])
                .focused(focus, equals: .pane)
        }
        .padding(Spacing.control)
    }

    private var noteSubject: NoteSubject? {
        switch entry.destination {
        case .ticket(let ticket): .ticket(ticket)
        case .triage(let triage): .triage(triage)
        default: nil
        }
    }
}
