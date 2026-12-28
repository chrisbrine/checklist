import ChecklistCapture
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI
import UniformTypeIdentifiers

package struct DetailAttachFilesView: View {
    package typealias Selection = (revision: Int64, droppedURLs: [URL])

    let ticket: WatchID
    let client: ChecklistClient
    let entry: CommitEntry
    let selection: Selection?
    let didChange: () -> Void

    package init(
        ticket: WatchID,
        client: ChecklistClient,
        entry: CommitEntry = .native,
        selection: Selection? = nil,
        didChange: @escaping () -> Void
    ) {
        self.ticket = ticket
        self.client = client
        self.entry = entry
        self.selection = selection
        self.didChange = didChange
    }
    @Environment(\.dismiss) private var dismiss
    @State private var draft = DetailFilesDraft()
    @State private var choseFiles = false
    @State private var ready = false
    @State private var busy = false
    @State private var issue: String?
    @State private var active = false
    @State private var lease: DetailDraftLease?

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            heading("Attach files")
            if ready { files }
            else if issue == nil { ProgressView("Restoring attached-file draft…") }
            if let issue { Text(issue).foregroundStyle(Color.checklistSecondaryText) }
            buttons
        }
        .padding(Spacing.page)
        .frame(minWidth: 430, idealWidth: 510)
        .fileImporter(isPresented: $choseFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            choose(result)
        }
        .task { await restore() }
        .onAppear { active = true }
        .onDisappear {
            active = false
            if !busy { release() }
        }
        .dropDestination(for: URL.self) { urls, _ in accept(urls) }
        .interactiveDismissDisabled(busy)
    }

    @ViewBuilder private var files: some View {
        if draft.files.isEmpty { Text("Choose the local files to upload to this ticket.").foregroundStyle(.secondary) }
        ForEach(draft.files) { file in fileRow(file) }
        if !draft.settled.isEmpty {
            Text("Some uploads have a committed receipt waiting to be recorded locally.")
                .foregroundStyle(Color.checklistSecondaryText)
        }
    }

    private func fileRow(_ file: StagedTicketAttachment) -> some View {
        HStack {
            Label(file.name, systemImage: "doc")
            Spacer()
            if draft.locked == file.id {
                Text("Pending").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            } else {
                Button("Remove \(file.name)", systemImage: "xmark") { removePressed(file) }
                    .labelStyle(.iconOnly).disabled(busy)
            }
        }
    }

    private var buttons: some View {
        HStack {
            Button("Choose files…") { choseFiles = true }.disabled(!ready || busy)
            Button("Paste image or files", action: paste).disabled(!ready || busy)
            Spacer()
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction).disabled(busy)
            let canSend = ready && !busy && (!draft.files.isEmpty || !draft.settled.isEmpty)
            CommitButton(draft.locked == nil ? "Upload and attach" : "Resume upload", key: "attach-upload",
                         entry: entry, style: (true, false, canSend), action: sendPressed)
        }
    }

    private func paste() {
        guard ready, !busy else { return }
        guard let input = CaptureInput.clipboard() else {
            issue = "The clipboard has no image or files."
            return
        }
        Task { await stage(input) }
    }

    @discardableResult
    private func accept(_ urls: [URL]) -> Bool {
        let input = CaptureInput(files: urls)
        guard ready, !busy, !input.files.isEmpty else { return false }
        Task { await stage(input) }
        return true
    }

    private func choose(_ result: Result<[URL], any Error>) {
        switch result {
        case .success(let urls): accept(urls)
        case .failure(let error): issue = ownerIssue(error)
        }
    }

    private func removePressed(_ file: StagedTicketAttachment) { Task { await remove(file) } }
    private func sendPressed() { Task { await send() } }

    private func restore() async {
        do {
            let scope = try await client.currentScope()
            try Task.checkCancellation()
            guard let acquired = DetailDraftLease.acquire(scope: scope, draft: DetailFilesDraft.target(on: ticket)) else {
                issue = "This ticket’s attachment draft is open in another window."
                return
            }
            lease = acquired
            let saved = try await DetailFilesDraft.read(client, ticket: ticket)
            try Task.checkCancellation()
            guard try await client.currentScope() == scope else { throw ClientError.stale }
            draft = saved
            ready = true
            if let urls = selection?.droppedURLs, !urls.isEmpty { accept(urls) }
        } catch {
            release()
            if !(error is CancellationError) { issue = ownerIssue(error) }
        }
    }

    private func stage(_ input: CaptureInput) async {
        guard !busy, ready, active else { return }
        busy = true
        defer { finish() }
        issue = nil
        var files: [StagedTicketAttachment] = []
        do {
            files = try await input.stage()
            guard active else { throw CancellationError() }
            var next = draft
            next.files.append(contentsOf: files)
            try await save(next)
        } catch {
            files.forEach { $0.discard() }
            if !(error is CancellationError) { issue = ownerIssue(error) }
        }
    }

    private func remove(_ file: StagedTicketAttachment) async {
        guard !busy, ready, draft.locked != file.id else { return }
        busy = true
        defer { finish() }
        do {
            var next = draft
            next.files.removeAll { $0.id == file.id }
            try await save(next)
            file.discard()
        } catch { issue = ownerIssue(error) }
    }

    private func send() async {
        guard !busy, ready else { return }
        busy = true
        defer { finish() }
        issue = nil
        do {
            try await acknowledge()
            while active, let file = draft.files.first {
                if try await !sendOne(file) { break }
            }
        } catch { issue = ownerIssue(error) }
    }

    private func sendOne(_ file: StagedTicketAttachment) async throws -> Bool {
        guard draft.locked == nil || draft.locked == file.id else { throw ClientError.invalidResponse }
        let original = draft
        var next = original
        next.locked = file.id
        try await save(next)
        let result: OwnerResult
        do {
            result = try await file.send(to: ticket, using: client, displayedRevision: selection?.revision)
        } catch WatchIssue.changed {
            // A stale selection failed before reservation. Preserve any earlier lock.
            try await save(original)
            throw WatchIssue.changed
        }
        guard case .committed(let command, _) = result else { return false }
        next = draft
        next.files.removeAll { $0.id == file.id }
        next.locked = nil
        next.settled.append(.init(file: file, command: command))
        try await save(next)
        didChange()
        try await acknowledge()
        return true
    }

    private func acknowledge() async throws {
        while let item = draft.settled.first {
            try await item.file.acknowledge(item.command, ticket: ticket, using: client)
            var next = draft
            next.settled.removeFirst()
            try await save(next)
        }
    }

    private func save(_ next: DetailFilesDraft) async throws {
        guard let lease, try await client.currentScope() == lease.scope else { throw ClientError.stale }
        try await next.write(client, ticket: ticket)
        draft = next
    }

    private func finish() {
        busy = false
        if !active { release() }
    }

    private func release() {
        lease?.release()
        lease = nil
        ready = false
    }
}
