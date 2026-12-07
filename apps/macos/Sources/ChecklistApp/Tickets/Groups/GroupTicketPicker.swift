import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct GroupTicketPicker: View {
    let gateway: GroupGateway
    let scope: Scope
    @Binding var selection: GroupTicket?

    @State private var search = ""
    @State private var surface = WatchTicketSurface.current
    @State private var tickets: [GroupTicket] = []
    @State private var cursor: String?
    @State private var issue: String?
    @State private var loading = true
    @State private var read = UUID()

    struct Scope {
        var group: GroupRecord?
        var excluded: Set<OpaqueID> = []
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            TextField("Find a ticket in this project", text: $search).textFieldStyle(.roundedBorder)
            Picker("Ticket visibility", selection: $surface) {
                Text("Current").tag(WatchTicketSurface.current)
                Text("Done / Archived").tag(WatchTicketSurface.closed)
                if scope.group?.kind == .triage { Text("Trash").tag(WatchTicketSurface.trash) }
            }
            .pickerStyle(.segmented)
            rows
            controls
        }
        .task(id: query) { await start(query) }
    }

    private var query: WatchQuery {
        var query = WatchQuery(project: gateway.project, epic: scope.group?.kind == .epic ? scope.group?.id.id : nil)
        query.triage = scope.group?.kind == .triage ? scope.group?.id.id : nil
        query.surface = surface
        query.text = search
        return query
    }

    private var rows: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.compact) {
                ForEach(tickets) { ticket in row(ticket) }
            }
        }
        .frame(height: 168)
        .checklistCard(padding: Spacing.control)
        .disabled(loading && tickets.isEmpty)
    }

    private func row(_ ticket: GroupTicket) -> some View {
        Button {
            selection = ticket
        } label: {
            HStack {
                Text(ticket.label).checklistFont(.body)
                Spacer()
                if selection?.id == ticket.id { Image(systemName: "checkmark").accessibilityHidden(true) }
            }
            .padding(Spacing.compact)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selection?.id == ticket.id ? .isSelected : [])
    }

    @ViewBuilder private var controls: some View {
        if loading { ProgressView("Loading tickets") }
        else if let issue {
            Text(issue).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            Button("Retry tickets") { Task { await start(query) } }
        } else if let cursor {
            Button("Load more tickets") { Task { await load(query, cursor: cursor, generation: read) } }
        } else if tickets.isEmpty {
            Text("No matching tickets").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
        }
    }

    private func start(_ query: WatchQuery) async {
        let generation = UUID()
        read = generation
        selection = nil
        cursor = nil
        tickets = []
        await load(query, cursor: nil, generation: generation)
    }

    private func load(_ query: WatchQuery, cursor: String?, generation: UUID) async {
        guard generation == read else { return }
        loading = true
        issue = nil
        defer { if generation == read { loading = false } }
        do {
            let page = try await gateway.ticketPage(query, cursor: cursor)
            try Task.checkCancellation()
            guard generation == read else { return }
            let previous = Set(tickets.map(\.id))
            let next = try page.tasks.filter { !previous.contains($0.id) && !scope.excluded.contains($0.id.id.opaqueID) }
                .map(GroupTicket.init)
            tickets.append(contentsOf: next)
            guard cursor == nil || cursor.opaqueID != page.next.opaqueID else { throw ClientError.invalidResponse }
            self.cursor = page.next
        } catch is CancellationError {
        } catch {
            guard generation == read else { return }
            issue = GroupOperationError.message(error)
        }
    }
}
