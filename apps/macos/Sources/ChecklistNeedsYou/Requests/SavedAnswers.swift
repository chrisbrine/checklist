import ChecklistOwner
import SwiftUI

extension RequestDesk {
    package static func drafts(_ client: ChecklistClient) async -> [RequestTarget] {
        guard let scope = try? await client.currentScope(),
              let data = try? await client.savedRequestData(in: scope),
              (try? await client.currentScope()) == scope else { return [] }
        let targets = data.compactMap { project, bytes -> RequestTarget? in
            guard let draft = try? JSONDecoder().decode(RequestDraft.self, from: bytes),
                  !draft.isEmpty, let request = draft.history.request else { return nil }
            return RequestTarget(project: project, request: request)
        }
        return Array(Set(targets))
    }

    package static func confirmQuit() async -> Bool {
        for desk in Array(dirty.values) { try? await desk.flush() }
        let remaining = dirty.values.filter { $0.request != nil }
        guard !remaining.isEmpty else { return true }
        let alert = NSAlert()
        alert.messageText = remaining.count == 1 ? "1 answer is not saved" : "\(remaining.count) answers are not saved"
        alert.informativeText = "If Checklist stops, the unsaved text is lost."
        alert.addButton(withTitle: "Stay")
        alert.addButton(withTitle: "Copy and quit")
        alert.addButton(withTitle: "Quit without it")
        switch alert.runModal() {
        case .alertSecondButtonReturn:
            NSPasteboard.general.clearContents()
            return NSPasteboard.general.setString(remaining.map { $0.draft.plainText }.joined(separator: "\n\n"), forType: .string)
        case .alertThirdButtonReturn: return true
        default: return false
        }
    }

    func savedAnswers() async -> [SavedAnswer] {
        guard let installation else { return [] }
        var saved: [SavedAnswer] = []
        for target in meter?.targets ?? [] where target.form.hasPrefix("request:") {
            guard let data = try? await client.draftSnapshot(target, in: installation).data,
                  let value = try? JSONDecoder().decode(RequestDraft.self, from: data) else { continue }
            saved.append(.init(id: target, content: data, draft: value))
        }
        guard self.installation == installation else { return [] }
        return saved.sorted { $0.date > $1.date }
    }

    func removeSaved(_ answer: SavedAnswer) async throws {
        guard let installation, try await client.currentScope() == installation,
              try await client.featureCommand(for: answer.id) == nil else { throw WatchIssue.changed }
        try await client.updateDraft(answer.id) { data in
            guard data == answer.content else { throw WatchIssue.changed }
            return nil
        }
        if request?.draftScope == answer.id, state == .saved, draft == answer.draft {
            draft = RequestDraft()
            version = UUID()
            permission?.revoke()
        }
    }
}

extension RequestDraft {
    var plainText: String {
        let values = Array(text.values) + Array(fileNotes.values) + history.alternatives.values.map(\.text)
        let names = files.values.flatMap { $0.map(\.name) }
        let choices = selections.values.flatMap { $0.map(\.rawValue) }
        return (values + names + choices + [explanation]).filter { !$0.isEmpty }.joined(separator: "\n")
    }
}

struct SavedAnswer: Identifiable, Sendable {
    let id: DraftScope
    let content: Data
    let draft: RequestDraft
    var date: Date { draft.history.edited ?? .distantPast }
    var title: String {
        let place = draft.history.project.flatMap { UUID(uuidString: $0) == nil && $0 != id.projectID ? $0 : nil } ?? "Earlier request"
        return [place, draft.history.name].filter { !$0.isEmpty }.joined(separator: " · ").stripText
    }
}

struct SavedAnswers: View {
    let desk: RequestDesk
    @State private var items: [SavedAnswer] = []
    @State private var removing: SavedAnswer?
    @State private var message: String?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading) {
            Text("Saved drafts").font(.headline)
            List(items, rowContent: entry)
            if let message { Text(verbatim: message) }
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .frame(width: 530, height: 360).padding()
        .task { items = await desk.savedAnswers() }
        .confirmationDialog("Remove this saved draft?", isPresented: Binding(
            get: { removing != nil }, set: { if !$0 { removing = nil } }
        ), presenting: removing) { answer in
            Button("Remove", role: .destructive) { remove(answer) }
        } message: { answer in Text(verbatim: answer.title) }
    }

    private func entry(_ item: SavedAnswer) -> some View {
        DisclosureGroup {
            Text(verbatim: item.draft.plainText).textSelection(.enabled)
            Button("Remove…") { removing = item }
        } label: { label(item) }
    }

    private func label(_ item: SavedAnswer) -> some View {
        HStack {
            Text(verbatim: item.title)
            Spacer()
            Text(ByteCountFormatter.string(fromByteCount: Int64(item.content.count), countStyle: .file))
            if let date = item.draft.history.edited { Text(date, style: .relative) }
        }
    }

    private func remove(_ item: SavedAnswer) {
        Task {
            do { try await desk.removeSaved(item); message = nil }
            catch { message = "Check the draft and any uncertain answer before removing it." }
            items = await desk.savedAnswers()
        }
    }
}

struct UncertainAnswers: View {
    let desk: RequestDesk
    @State private var commands: [String] = []
    @State private var names: [String: String] = [:]
    @State private var checking = false
    @State private var message = ""
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack {
            Text("Uncertain answers and actions").font(.headline)
            List(Array(commands.enumerated()), id: \.element) { index, id in
                item(index, id)
            }
            Text(verbatim: message)
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .frame(width: 440, height: 320).padding().task { await refresh() }
    }

    private func item(_ index: Int, _ id: String) -> some View {
        HStack {
            Text("\(index + 1). \(names[id] ?? "Action")")
            Spacer()
            Button("Check receipt") { Task { await check(id) } }.disabled(checking)
        }
    }

    private func refresh() async {
        do {
            commands = try await desk.client.pendingCommandIDs()
            for id in commands {
                guard let feature = try? await desk.client.pendingFeature(for: id) else { continue }
                names[id] = switch feature.method {
                case "human_request_answer": "Answer"
                case "human_request_snooze": "Change snooze"
                case "human_request_cancel": "Cancel request"
                default: "Other action"
                }
            }
        } catch { message = answerIssue(error) }
    }

    private func check(_ id: String) async {
        checking = true
        defer { checking = false }
        do {
            let found = try await OwnerResult.reconcilePendingCommand(id, using: desk.client)
            message = found ? "Receipt found." : "No receipt yet."
            await refresh()
            desk.version = UUID()
        } catch { message = answerIssue(error) }
    }
}
