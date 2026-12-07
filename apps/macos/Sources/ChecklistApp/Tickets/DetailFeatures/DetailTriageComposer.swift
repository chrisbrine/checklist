import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct DetailTriageComposer: View {
    let id: WatchID
    let client: ChecklistClient
    let didSend: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var draft = DetailTriageDraft()
    @State private var destination: DetailNoteDestination?
    @State private var ready = false
    @State private var busy = false
    @State private var changed = false
    @State private var pending: String?
    @State private var settled: String?
    @State private var issue: String?
    @State private var lease: DetailDraftLease?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            heading("Add Triage note")
            content
            if let issue { Text(issue).foregroundStyle(Color.checklistSecondaryText) }
            if let settled { Text(settled).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
            buttons
        }
        .padding(Spacing.page)
        .frame(minWidth: 450)
        .task { await prepare() }
        .task(id: draft) { await autosave() }
        .onDisappear { lease?.release() }
        .interactiveDismissDisabled(ready || busy)
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            TextField("Note", text: $draft.body, axis: .vertical)
                .textFieldStyle(.roundedBorder).lineLimit(4...8)
                .disabled(!ready || busy || pending != nil || settled != nil)
            if let destination { Text(destination.description).checklistFont(.caption) }
            if changed { changedDestination }
        }
    }

    private var changedDestination: some View {
        HStack {
            Text("The Triage recipient changed.").foregroundStyle(Color.checklistSecondaryText)
            Button("Confirm current recipients") {
                draft.destination = destination?.digest ?? ""
                changed = false
            }
            .disabled(destination == nil || busy || pending != nil)
        }
        .checklistFont(.caption)
    }

    private var buttons: some View {
        HStack {
            Button("Close", action: closePressed).keyboardShortcut(.cancelAction).disabled(busy)
            Spacer()
            if pending != nil {
                Button("Check or retry saved note", action: submitPressed).disabled(busy)
            } else if settled == nil {
                Button("Refresh recipients", action: refreshPressed).disabled(!ready || busy)
                Button("Send Triage note", action: submitPressed)
                    .keyboardShortcut(.return, modifiers: .command)
                    .buttonStyle(.borderedProminent)
                    .disabled(!ready || !draft.valid || destination == nil || changed || busy)
            }
        }
    }

    private var journal: DraftScope { DetailTriageDraft.journal(id) }
    private func submitPressed() { Task { await send() } }
    private func refreshPressed() { Task { await inspectDestination() } }
    private func closePressed() { Task { await close() } }

    private func prepare() async {
        do {
            let scope = try await client.currentScope()
            try Task.checkCancellation()
            guard let acquired = DetailDraftLease.acquire(scope: scope, draft: journal) else {
                issue = "This Triage note draft is open in another window."
                return
            }
            lease = acquired
            try await restorePendingOrDraft()
            ready = true
            await inspectDestination()
        } catch is CancellationError { return }
        catch { issue = ownerIssue(error) }
    }

    private func restorePendingOrDraft() async throws {
        if let existing = try await client.featureCommand(for: journal) {
            pending = existing.id
            guard let bytes = existing.content else { throw ClientError.invalidResponse }
            draft = try JSONDecoder().decode(DetailTriageDraft.self, from: bytes)
        } else if let bytes = try await client.draft(for: journal) {
            draft = try JSONDecoder().decode(DetailTriageDraft.self, from: bytes)
        }
    }

    private func inspectDestination() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        issue = nil
        do {
            let current = try await DetailNoteDestination.read(.triage(id), using: client)
            destination = current
            changed = !draft.body.isEmpty && !draft.destination.isEmpty && draft.destination.opaqueID != current.digest.opaqueID
            if !changed, pending == nil { draft.destination = current.digest }
        } catch { issue = ownerIssue(error) }
    }

    private func autosave() async {
        guard ready, pending == nil, settled == nil, !Task.isCancelled else { return }
        do { try await persist() }
        catch is CancellationError { return }
        catch { issue = ownerIssue(error) }
    }

    private func persist() async throws {
        guard let lease, try await client.currentScope() == lease.scope else { throw ClientError.stale }
        try Task.checkCancellation()
        try await client.saveDraft(JSONEncoder().encode(draft), target: journal)
    }

    private func close() async {
        if ready, pending == nil, settled == nil {
            do { try await persist() }
            catch { issue = ownerIssue(error); return }
        }
        dismiss()
    }

    private func send() async {
        guard ready, !busy, pending != nil || (!changed && draft.valid) else { return }
        busy = true
        defer { busy = false }
        issue = nil
        do {
            if pending == nil { try await persist() }
            let result = try await execute()
            pending = result.id
            if case .committed(let command, let note) = result {
                try await accept(command, note: note)
            }
        } catch {
            issue = ownerIssue(error)
            pending = (try? await client.featureCommand(for: journal))?.id
        }
    }

    private func execute() async throws -> OwnerResult {
        guard let lease, try await client.currentScope() == lease.scope else { throw ClientError.stale }
        let command = try draft.action(id, client: client)
        if let pending { return try await command.retry(pending, using: client, scope: lease.scope, feature: journal) }
        return try await command.send(using: client, scope: lease.scope,
                                      feature: .init(scope: journal, content: JSONEncoder().encode(draft)))
    }

    private func accept(_ command: String, note: WatchValue) async throws {
        guard DetailHistoryRecord(note, within: .triage(id))?.target == .triage(id) else {
            throw ClientError.invalidResponse
        }
        try await client.retireFeature(journal, commandID: command, removeDraft: true)
        settled = note["delivery_status"].string == "saved_for_pickup" ? "Saved for pickup" : "Note queued"
        pending = nil
        didSend()
    }
}
