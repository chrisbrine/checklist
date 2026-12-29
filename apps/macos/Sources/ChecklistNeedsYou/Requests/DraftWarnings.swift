import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct AnswerAuxiliaryStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label.checklistFont(.body).padding(.horizontal, 10).padding(.vertical, 5)
            .background(Color.primary.opacity(configuration.isPressed ? 0.2 : 0.08), in: RoundedRectangle(cornerRadius: 6))
    }
}

struct DraftWarnings: View {
    let desk: RequestDesk
    @State private var saving = false
    @State private var showSaved = false
    @State private var fileIssue: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let problem = desk.problem {
                OwnerIssueBanner(problem)
                recovery
            } else if saving { Text("Saving…") }
            if let fileIssue { OwnerIssueBanner(fileIssue) }
            capacity
            ForEach(Array(desk.earlierPanels.keys), id: \.self) { id in earlier(id, desk.version) }
            ForEach(desk.projection.fields.keys.sorted(by: { $0.rawValue < $1.rawValue }), id: \.self) { key in
                if let field = desk.projection.fields[key] { conflicts(key, field) }
            }
        }
        .buttonStyle(AnswerAuxiliaryStyle())
        .sheet(isPresented: $showSaved) { SavedAnswers(desk: desk) }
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

    @ViewBuilder private var capacity: some View {
        if desk.problem != nil || (desk.meter?.room ?? .max) < 65_536 {
            HStack {
                if desk.problem == nil { Text("Little room for drafts on this Mac.") }
                Button("Show saved drafts…") { showSaved = true }
            }
        }
    }

    private var recovery: some View {
        HStack {
            Button("Copy my text") { copyText() }
            Button("Try again") { Task { try? await desk.flush() } }
        }
    }

    @ViewBuilder private func conflicts(_ key: OpaqueID, _ field: DraftField) -> some View {
        let version = desk.version
        if let prior = desk.draft.history.priorChoices?[key] { Text(verbatim: "Before: " + prior.stripText) }
        if let text = field.second {
            Text(verbatim: "Also written in another window: “\(text)”").textSelection(.enabled)
            HStack {
                Button("Use this") { desk.resolve(key.rawValue, seen: field.version, useSecond: true) }
                Button("Remove") { desk.resolve(key.rawValue, seen: field.version, useSecond: false) }
            }
        }
        ForEach(Array(field.beside.enumerated()), id: \.offset) { index, file in
            Text(verbatim: "Not added, because the list changed: “\(file.name)”")
            HStack {
                Button("Use it here") { desk.resolveFile(index, field: key, use: true, version: version) }
                Button("Remove") { desk.resolveFile(index, field: key, use: false, version: version) }
            }
        }
    }

    @ViewBuilder private func earlier(_ id: UUID, _ version: UUID) -> some View {
        if let earlier = desk.earlierPanels[id], desk.projection.fields[earlier.note.field] != nil {
            let name = earlier.choice.url.lastPathComponent.stripText
            let label = earlier.choice.mode == .localReference ? "\(name) · stays on this Mac" : name
            HStack {
                Text(verbatim: "From the version before · " + label)
                Button("Use it here") { useEarlier(id, version) }
                Button("Remove") { desk.earlierPanels[id] = nil }
            }
        }
    }

    private func useEarlier(_ id: UUID, _ version: UUID) {
        fileIssue = nil
        Task {
            do { try await desk.useEarlier(id, version) }
            catch { fileIssue = answerIssue(error) }
        }
    }

    private func copyText() {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(desk.draft.plainText, forType: .string)
    }
}
