import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

package struct DetailAttachmentLookup: View {
    let ticket: WatchID
    let client: ChecklistClient
    let entry: CommitEntry
    let didChange: () -> Void

    package init(ticket: WatchID, client: ChecklistClient, entry: CommitEntry = .native, didChange: @escaping () -> Void) {
        self.ticket = ticket
        self.client = client
        self.entry = entry
        self.didChange = didChange
    }
    @Environment(\.dismiss) private var dismiss
    @State private var attachment = ""
    @State private var pending = false
    @State private var issue: String?
    @State private var result: DetailAttachmentLink?

    package var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Spacing.group) {
                heading("Find attachment link")
                query
                if let result {
                    DetailAttachmentLinkEditor(link: result, client: client, entry: entry, didChange: didChange).id(result.id)
                }
                if let issue { Text(issue).foregroundStyle(Color.checklistSecondaryText) }
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(Spacing.page)
        }
        .frame(minWidth: 470, minHeight: 300)
        .onChange(of: attachment) { _, _ in result = nil; issue = nil }
    }

    private var query: some View {
        HStack {
            TextField("Attachment ID", text: $attachment).textFieldStyle(.roundedBorder).disabled(pending)
            Button("Find", action: find).disabled(attachment.isEmpty || pending)
            if pending { ProgressView().controlSize(.small) }
        }
    }

    private func find() { Task { await read() } }

    private func read() async {
        guard !pending else { return }
        pending = true
        defer { pending = false }
        issue = nil
        result = nil
        do {
            let link = try await DetailAttachmentLink.read(id: attachment.opaqueID, ticket: ticket, using: client)
            try Task.checkCancellation()
            result = link
        } catch is CancellationError { return }
        catch { issue = ownerIssue(error) }
    }
}
