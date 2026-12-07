import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct DetailNoteAttachmentPicker: View {
    let ticket: WatchID
    let client: ChecklistClient
    @Binding var selected: [OwnerNoteAttachment]
    @Environment(\.dismiss) private var dismiss
    @State private var items: [OwnerNoteAttachment] = []
    @State private var next: String?
    @State private var cursors: Set<String> = []
    @State private var readID = UUID()
    @State private var issue: String?
    @State private var namespace = UUID().uuidString
    @State private var loading = false

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            heading("Include ticket attachments")
            if let issue { Text(issue) }
            if loading { ProgressView("Reading attachments…") }
            List(items, rowContent: itemRow)
            footer
        }
        .padding(Spacing.page)
        .frame(width: 510, height: 420)
        .task(id: readID) { await load() }
    }

    private func itemRow(_ item: OwnerNoteAttachment) -> some View {
        Toggle(item.title, isOn: choice(item))
            .disabled(selected.count >= OwnerNoteAttachment.maxPerNote && !selected.contains { $0.id == item.id })
    }

    private var footer: some View {
        HStack {
            if next != nil || issue != nil {
                Button(issue == nil ? "Load more" : "Retry") { readID = UUID() }.disabled(loading)
            }
            Spacer()
            Button("Done") { dismiss() }.keyboardShortcut(.defaultAction)
        }
    }

    private func choice(_ item: OwnerNoteAttachment) -> Binding<Bool> {
        Binding(get: { selected.contains { $0.id == item.id } }, set: { include in
            selected.removeAll { $0.id == item.id }
            if include && selected.count < OwnerNoteAttachment.maxPerNote { selected.append(item) }
        })
    }

    private func load() async {
        loading = true
        defer { loading = false }
        do {
            var args = [URLQueryItem(name: "limit", value: "40")]
            if let next { args.append(.init(name: "cursor", value: next)) }
            let row = try await client.ownerRead(["v1", "projects", ticket.project, "tickets", ticket.id, "attachments"],
                                                 project: ticket.project, arguments: args, namespace: namespace)
            try Task.checkCancellation()
            if let cursor = row["next_cursor"].string, !cursors.insert(cursor).inserted {
                next = nil
                throw ClientError.invalidResponse
            }
            next = row["next_cursor"].string
            var present = Set(items.map(\.id))
            let values = row["attachments"].array + row["items"].array + row.array
            items += values.compactMap { OwnerNoteAttachment($0, ticket: ticket) }.filter { present.insert($0.id).inserted }
            issue = items.isEmpty && next == nil ? "No available managed attachments." : nil
        } catch is CancellationError {} catch { issue = ownerIssue(error) }
    }
}
