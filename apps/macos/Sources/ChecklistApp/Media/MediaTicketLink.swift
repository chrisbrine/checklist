import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package enum MediaLinkTarget {
    case round(WatchValue), item(WatchValue)

    package func command(ticket: String?) throws -> MediaCommand {
        let record = switch self { case .round(let row), .item(let row): row }
        let id = try record.requiredText("id")
        var fields: [String: WatchValue] = [
            "expected_revision": .integer(try record.requiredRevision()), "task_id": ticket.map(WatchValue.string) ?? .null
        ]
        switch self {
        case .round:
            fields["round_id"] = .string(id)
            return .init(title: "Update linked ticket", method: "media_round_link_task", subject: id, fields: fields)
        case .item:
            fields["round_id"] = .string(try record.requiredText("round_id"))
            fields["item_id"] = .string(id)
            return .init(title: "Update linked ticket", method: "media_item_link_task", subject: id, fields: fields)
        }
    }
}

struct MediaTicketLink: View {
    let api: MediaClient
    let target: MediaLinkTarget
    let committed: () -> Void

    @State private var search = ""
    @State private var rows: [MediaRow] = []
    @State private var selection: String?
    @State private var next: String?
    @State private var issue: String?
    @State private var status = MediaCommandState()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Link a ticket").checklistFont(.title)
            TextField("Search this project", text: $search)
            ticketList
            if let next {
                Button("Load more tickets") { loadMore(next) }
            }
            if let issue { MediaError(message: issue) }
            MediaCommandFeedback(status: status, recover: recover)
            controls
        }.padding(Spacing.page).frame(width: 535)
            .task(id: search) { await load() }
            .interactiveDismissDisabled(status.running || status.hasPending)
            .preference(key: MediaLinkPending.self, value: status.running || status.hasPending)
    }

    private var ticketList: some View {
        List(selection: $selection) {
            ForEach(rows) { row in
                let text = [row.record.text("key"), row.title].compactMap { $0 }.joined(separator: " · ")
                Text(text).tag(row.id)
            }
        }.frame(height: 210)
    }

    private func recover(_ retry: Bool) {
        Task { if await status.recover(using: api, retry: retry) != nil { committed() } }
    }

    private func loadMore(_ cursor: String) { Task { await load(after: cursor) } }

    private var controls: some View {
        HStack {
            Button("Clear link") { Task { await link(nil) } }
            Spacer()
            Button("Link selected ticket") { Task { await link(selection) } }
                .buttonStyle(.borderedProminent).disabled(selection == nil)
        }.disabled(status.running || status.hasPending)
    }

    private func load(after cursor: String? = nil) async {
        let query = search
        if cursor == nil { rows = []; next = nil; selection = nil }
        do {
            if cursor == nil { try await Task.sleep(for: .milliseconds(180)) }
            let data = try await api.tickets(text: query, after: cursor)
            try Task.checkCancellation()
            guard search == query else { return }
            let page = try data.requireArray("tasks").map { try MediaRow($0) }
            guard page.allSatisfy({ $0.record["project_id"].string.opaqueID == api.project.opaqueID }) else {
                throw ClientError.invalidResponse
            }
            install(page, response: data, append: cursor != nil)
        } catch is CancellationError {} catch {
            if !Task.isCancelled, search == query { issue = ownerIssue(error) }
        }
    }

    private func install(_ page: [MediaRow], response: WatchValue, append: Bool) {
        let combined = append ? rows + page : page
        rows = combined.reduce(into: [MediaRow]()) { result, row in
            if !result.contains(where: { $0.id.opaqueID == row.id.opaqueID }) { result.append(row) }
        }
        next = response["next_cursor"].string
        issue = nil
    }

    private func link(_ id: String?) async {
        do {
            if await status.send(try target.command(ticket: id), using: api) != nil { committed() }
        } catch { issue = ownerIssue(error) }
    }
}

extension MediaClient {
    package func tickets(text: String, after cursor: String?) async throws -> WatchValue {
        var args = [URLQueryItem(name: "limit", value: "25")]
        if !text.isEmpty { args.append(.init(name: "text", value: text)) }
        if let cursor { args.append(.init(name: "cursor", value: cursor)) }
        return try await client.ownerRead(["v1", "projects", project, "tickets"], project: project, arguments: args)
    }
}
