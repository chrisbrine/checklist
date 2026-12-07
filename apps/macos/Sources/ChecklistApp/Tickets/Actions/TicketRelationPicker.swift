import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct TicketRelationPicker: View {
    let context: TicketFormContext
    @Binding var selection: WatchID?

    @State private var search = ""
    @State private var includeClosed = false
    @State private var page: WatchTicketPage?
    @State private var issue: String?
    @State private var loading = false
    @State private var read = UUID()
    @State private var reader = UUID()

    private var query: WatchQuery {
        var query = WatchQuery(project: context.target.id.project)
        query.surface = includeClosed ? .closed : .current
        query.text = search
        query.grouping = .none
        return query
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            TextField("Search project tickets", text: $search)
            Toggle("Search done and archived tickets", isOn: $includeClosed)
            if loading { ProgressView("Finding tickets…").controlSize(.small) }
            if let issue {
                Text(issue).foregroundStyle(.orange)
                Button("Retry search", action: retry)
            }
            if let page { results(page) }
        }
        .task(id: query) { await fetch() }
    }

    private func results(_ page: WatchTicketPage) -> some View {
        let rows = page.tasks.filter { $0.id != context.target.id }
        return VStack(alignment: .leading, spacing: Spacing.tight) {
            ticketPicker(rows)
            if rows.isEmpty && page.next == nil { Text("No matching tickets.").foregroundStyle(.secondary) }
            if let next = page.next {
                Button("More tickets") { more(next) }.disabled(loading)
            }
        }
    }

    private func retry() { Task { await fetch() } }
    private func more(_ cursor: String) { Task { await fetch(cursor) } }

    private func ticketPicker(_ rows: [WatchRow]) -> some View {
        Picker("Ticket", selection: $selection) {
            Text("Choose a ticket").tag(WatchID?.none)
            ForEach(rows) { row in Text(label(row)).tag(Optional(row.id)) }
        }
    }

    private func label(_ row: WatchRow) -> String {
        let key = row.value["key"].textValue
        return [key, row.title].compactMap { $0 }.joined(separator: " · ")
    }

    private func fetch(_ cursor: String? = nil) async {
        let selectedQuery = query
        let readID = UUID()
        read = readID
        loading = true
        issue = nil
        if cursor == nil {
            page = nil
            selection = nil
        }
        defer { if read == readID { loading = false } }
        do {
            if cursor == nil { try await Task.sleep(for: .milliseconds(180)) }
            let response = try await context.client.read(request(selectedQuery, cursor: cursor)).decode(WatchValue.self)
            let candidate = try WatchTicketPage(response, project: context.target.id.project, excluding: [])
            guard !Task.isCancelled, read == readID, query == selectedQuery else { return }
            page = cursor == nil ? candidate : page?.appending(candidate) ?? candidate
        } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            if !Task.isCancelled, read == readID, query == selectedQuery { await fetch() }
        } catch {
            if !Task.isCancelled, read == readID, query == selectedQuery { issue = TicketActionIssue.message(error) }
        }
    }

    private func request(_ query: WatchQuery, cursor: String?) throws -> ProjectionQuery {
        let request = try query.request(cursor: cursor, generation: reader.uuidString)
        return .init(request.path, arguments: request.arguments, projectID: request.projectID,
                     scopeGeneration: request.scopeGeneration, reusable: false)
    }
}
