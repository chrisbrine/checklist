import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct TicketRowsPreview: View {
    private let ticket: WatchID
    private let key: String
    private let model: WatchModel
    @Environment(\.dismiss) private var dismiss
    @State private var read: WatchLoad<[EvidenceTarget]> = .loading
    @State private var selected: EvidenceTarget?
    @State private var more: String?
    @State private var loadingMore = false
    @State private var pageIssue: String?

    package init(ticket: WatchID, key: String, model: WatchModel) {
        self.ticket = ticket
        self.key = key
        self.model = model
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            Text(visible ? key : "Ticket evidence").checklistFont(.pageTitle)
            if visible { attachmentContent }
            else { Text("Ticket evidence is unavailable.").foregroundStyle(.secondary) }
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .padding(Spacing.section)
        .frame(width: 500)
        .task(id: visible) { if visible { await fetch() } }
    }

    private var visible: Bool {
        model.status == .current && model.projects.value?.contains {
            $0.id.project.opaqueID == ticket.project.opaqueID
        } == true
    }

    @ViewBuilder private var attachmentContent: some View {
        switch read {
        case .loading: ProgressView("Loading ticket attachments…")
        case .failed(let issue): failure(issue.title)
        case .loaded(let targets): attachments(targets)
        }
    }

    @ViewBuilder private func attachments(_ targets: [EvidenceTarget]) -> some View {
        if targets.isEmpty { Text("No attachments.").foregroundStyle(.secondary) }
        else {
            Picker("Attachment", selection: $selected) {
                ForEach(targets, id: \.self) { Text($0.name).tag(Optional($0)) }
            }
            if let selected {
                Button("Open in Ticket") { dismiss(); model.open(.ticket(ticket)) }
                ScrollView { EvidenceView(target: selected, client: model.client, connected: visible).id(selected) }
                    .frame(maxHeight: 410)
            }
        }
        if let pageIssue { Text(pageIssue).foregroundStyle(.secondary) }
        if let more {
            Button("More attachments") { continueRead(more) }.disabled(loadingMore)
        }
    }

    private func failure(_ title: String) -> some View {
        HStack {
            Text(title).foregroundStyle(.secondary)
            Button("Retry") { continueRead(nil) }
        }
    }

    private func continueRead(_ cursor: String?) { Task { await fetch(cursor: cursor) } }

    private func fetch(cursor: String? = nil) async {
        guard let client = model.client, visible, !loadingMore else { return }
        if cursor == nil { read = .loading; more = nil; selected = nil }
        loadingMore = true
        defer { loadingMore = false }
        do {
            let page = try await getPage(client, cursor)
            guard !Task.isCancelled, visible, model.client === client else { return }
            let current = read.value ?? []
            var seen = Set(current)
            let all = current + page.targets.filter { seen.insert($0).inserted }
            read = .loaded(all)
            if selected == nil { selected = all.first }
            more = page.more
            pageIssue = nil
        } catch {
            guard !Task.isCancelled, visible, model.client === client else { return }
            if cursor == nil { read = .failed(WatchIssue(error)) }
            else { pageIssue = WatchIssue(error).title }
        }
    }

    private func getPage(_ client: ChecklistClient, _ cursor: String?) async throws
        -> (targets: [EvidenceTarget], more: String?) {
        let id = ticket
        let path = ["v1", "projects", id.project, "tickets", id.id, "attachments"]
        var query: [URLQueryItem] = [.init(name: "limit", value: "25")]
        if let cursor { query.append(.init(name: "cursor", value: cursor)) }
        let data = try await client.ownerRead(path, project: id.project, arguments: query)
        let targets = try data.requireArray("attachments").compactMap { EvidenceTarget($0, ticket: id) }
        return (targets, data["next_cursor"].string)
    }
}
