import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct DetailRequestHistory: View {
    let ticket: WatchID
    let revision: Int64
    let generation: String?
    let client: ChecklistClient
    @State private var expanded = false

    var body: some View {
        DisclosureGroup("Owner request history", isExpanded: $expanded) {
            if expanded {
                DetailRequestPages(ticket: ticket, query: .init(ticket: ticket, revision: revision, generation: generation),
                                   client: client)
            }
        }
    }

    struct Identity: Hashable {
        let ticket: WatchID
        let revision: Int64
        let generation: String?
        let client: ObjectIdentifier
    }
}

struct DetailRequestHistoryRow: Identifiable {
    let reference: DetailRequestReference
    let summary: WatchValue
    let savedResponse: OpaqueID?
    var id: OpaqueID { reference.id }

    init?(_ summary: WatchValue, ticket: WatchID) {
        guard let reference = DetailRequestReference(summary: summary, ticket: ticket) else { return nil }
        self.reference = reference
        self.summary = summary
        savedResponse = summary["latest_response_id"].string.flatMap { $0.isEmpty ? nil : $0.opaqueID }
    }
}

private struct DetailRequestPages: View {
    let ticket: WatchID
    let query: OwnerTicketContextQuery
    let client: ChecklistClient
    @State private var reader = UUID()
    @State private var rows: [DetailRequestHistoryRow] = []
    @State private var cursor: String?
    @State private var next: String?
    @State private var loaded = false
    @State private var issue: WatchIssue?
    @State private var selected: Selection?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            ForEach(rows, content: row)
            if let issue { Text(issue.title).foregroundStyle(.secondary) }
            if !loaded { ProgressView().controlSize(.small) }
            if loaded, rows.isEmpty, next == nil, issue == nil {
                Text("No owner requests recorded.").foregroundStyle(.secondary)
            }
            if let next {
                Button("Load more request history") { cursor = next }.disabled(!loaded)
            }
        }
        .task(id: cursor.opaqueID) { await load(cursor) }
        .sheet(item: $selected) {
            DetailRequestPreview(reference: $0.reference, client: client, response: $0.response)
        }
    }

    private func row(_ row: DetailRequestHistoryRow) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Button(row.summary.text("title") ?? "Owner request") { selected = .init(reference: row.reference) }
                .buttonStyle(.link)
            facts(row.summary, fields: ["state", "requester_display", "created_at"])
            if let saved = row.savedResponse {
                Button("View saved response") { selected = .init(reference: row.reference, response: saved) }
                    .buttonStyle(.link)
            }
        }
    }

    private func load(_ cursor: String?) async {
        loaded = false
        do {
            let page = try await query.read(using: client, cursor: cursor, reader: reader)
            try Task.checkCancellation()
            try receive(page, cursor: cursor)
            loaded = true
        } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil && !Task.isCancelled {
            rows = []
            next = nil
            selected = nil
            self.cursor = nil
        } catch {
            guard !Task.isCancelled else { return }
            rows = []
            next = nil
            selected = nil
            issue = WatchIssue(error)
            loaded = true
        }
    }

    private func receive(_ page: OwnerTicketContext?, cursor: String?) throws {
        guard cursor == nil || page?.next.opaqueID != cursor.opaqueID else { throw ClientError.invalidResponse }
        var seen = Set(rows.map(\.id))
        rows += (page?.rows("human_requests") ?? []).compactMap { DetailRequestHistoryRow($0, ticket: ticket) }
            .filter { seen.insert($0.id).inserted }
        next = page?.next
        issue = nil
    }

    private struct Selection: Identifiable {
        let id = UUID()
        let reference: DetailRequestReference
        var response: OpaqueID?
    }
}
