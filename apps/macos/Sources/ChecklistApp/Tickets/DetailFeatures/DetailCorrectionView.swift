import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

package struct DetailCorrectionView: View {
    let note: DetailHistoryRecord
    let client: ChecklistClient
    let entry: CommitEntry
    let didChange: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var draft: DetailNoteCorrection
    @State private var destination: DetailNoteDestination?
    @State private var pending: String?
    @State private var scope: InstallationScope?
    @State private var busy = false
    @State private var confirm = false
    @State private var issue: String?
    @State private var receipt: String?

    package init(
        note: DetailHistoryRecord,
        client: ChecklistClient,
        entry: CommitEntry = .native,
        didChange: @escaping () -> Void
    ) {
        self.note = note
        self.client = client
        self.entry = entry
        self.didChange = didChange
        _draft = State(initialValue: .init(body: note.value["body"].string ?? ""))
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            heading("Correct or retract note")
            Text("The original and its delivery receipts stay in history.").foregroundStyle(Color.checklistSecondaryText)
            if let issue { Text(issue).foregroundStyle(Color.checklistSecondaryText) }
            composer.disabled(busy || pending != nil || receipt != nil)
            if let receipt { Text("Saved · \(receipt)").checklistFont(.caption).textSelection(.enabled) }
            actions
        }
        .padding(Spacing.page)
        .frame(minWidth: 460)
        .task { await restore() }
        .onChange(of: draft.kind) { _, _ in confirm = false }
        .onChange(of: draft.body) { _, _ in confirm = false }
        .confirmationDialog(
            draft.kind.title + " this note?",
            isPresented: Binding(get: { entry == .native && confirm }, set: { confirm = $0 }),
            titleVisibility: .visible
        ) {
            Button("Sign and send", role: draft.kind == .retraction ? .destructive : nil, action: submitPressed)
        } message: {
            if let destination { Text(destination.description) }
        }
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Picker("Action", selection: $draft.kind) {
                ForEach(DetailNoteCorrection.Kind.allCases, id: \.self) { Text($0.title).tag($0) }
            }
            .pickerStyle(.segmented)
            .onChange(of: draft.kind) { _, kind in
                draft.body = kind == .correction ? note.value["body"].string ?? "" : ""
            }
            TextField(draft.kind == .retraction ? "Retraction reason" : "Corrected note", text: $draft.body, axis: .vertical)
                .textFieldStyle(.roundedBorder).lineLimit(4...8)
            if let destination { Text(destination.description).checklistFont(.caption) }
        }
    }

    private var actions: some View {
        HStack {
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
            Spacer()
            if pending != nil {
                CommitButton("Check or retry saved note", key: "correction-retry", entry: entry,
                             style: (false, false, !busy), action: submitPressed)
            } else if receipt == nil {
                Button("Refresh recipients", action: restorePressed).disabled(busy)
                submitControl
            }
        }
    }

    @ViewBuilder private var submitControl: some View {
        if entry == .page && confirm {
            pageConfirmControl
        } else {
            Button("Review change") { confirm = true }
                .buttonStyle(.borderedProminent).keyboardShortcut(.return, modifiers: .command)
                .disabled(!draft.valid || destination == nil || busy)
        }
    }

    private var pageConfirmControl: some View {
        let canSend = draft.valid && destination != nil && !busy
        return HStack(spacing: Spacing.small) {
            Text(verbatim: draft.kind.title + " this note?").checklistFont(.caption)
            Button("Cancel") { confirm = false }.disabled(busy)
            CommitButton("Sign and send", key: "correction-send", entry: .page,
                         style: (true, draft.kind == .retraction, canSend), action: submitPressed)
        }
    }

    private var journal: DraftScope { DetailNoteCorrection.journal(note.target, message: note.id) }
    private func submitPressed() { Task { await submit() } }
    private func restorePressed() { Task { await restore() } }

    private func restore() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        issue = nil
        do {
            let current = try await client.currentScope()
            guard scope == nil || scope == current else { throw ClientError.stale }
            scope = current
            _ = try await loadPending()
            destination = try await DetailNoteDestination.read(note.target, using: client)
            if pending == nil { draft.destination = destination?.digest ?? "" }
        } catch { issue = ownerIssue(error) }
    }

    /// A different window may have submitted a correction after the sheet opened.
    /// Show that exact pending form and wait for an explicit recovery click.
    private func loadPending() async throws -> Bool {
        guard let existing = try await client.featureCommand(for: journal) else { return false }
        let shown = pending.opaqueID == existing.id.opaqueID
        guard let content = existing.content else { throw ClientError.invalidResponse }
        draft = try JSONDecoder().decode(DetailNoteCorrection.self, from: content)
        pending = existing.id
        return !shown
    }

    private func submit() async {
        guard !busy, note.canRequestCorrection else { return }
        confirm = false
        busy = true
        defer { busy = false }
        issue = nil
        do {
            if try await loadPending() { throw WatchIssue.changed }
            let result = try await execute()
            pending = result.id
            if case .committed(let id, let value) = result {
                guard DetailHistoryRecord(value, within: note.target) != nil,
                      value["correction_of"].string.opaqueID == note.id else { throw ClientError.invalidResponse }
                try await client.retireFeature(journal, commandID: id)
                pending = nil
                receipt = id
                didChange()
            }
        } catch {
            issue = ownerIssue(error)
            if let existing = try? await client.featureCommand(for: journal) { pending = existing.id }
            else { pending = nil }
        }
    }

    private func execute() async throws -> OwnerResult {
        let action = try draft.ownerAction(on: note.target, message: note.id, using: client)
        guard let scope, try await client.currentScope() == scope else { throw ClientError.stale }
        if let pending { return try await action.retry(pending, using: client, scope: scope, feature: journal) }
        return try await action.send(using: client, scope: scope,
                                     feature: .init(scope: journal, content: JSONEncoder().encode(draft)))
    }
}
