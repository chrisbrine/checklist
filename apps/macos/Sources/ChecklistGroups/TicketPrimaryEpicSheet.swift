import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct TicketPrimaryEpicSheet: View {
    let ticket: GroupTicket
    let gateway: GroupGateway
    let refresh: () -> Void

    @State private var state: GroupMutationState
    @State private var preparation: PreparedMembership?
    @State private var selected: GroupRecord?
    @State private var source: GroupRecord?
    @State private var sourceIssue: String?

    init(ticket: GroupTicket, gateway: GroupGateway, refresh: @escaping () -> Void) {
        self.ticket = ticket
        self.gateway = gateway
        self.refresh = refresh
        _state = State(initialValue: GroupMutationState(using: gateway, feature: "move-ticket:" + ticket.id.id))
    }

    var body: some View {
        GroupDialog(title: "Primary Epic", running: state.running) {
            Text(ticket.label).checklistFont(.bodyStrong)
            contents
            footer
        }
        .task {
            await state.restore()
            if state.pendingID == nil { await loadSource() }
        }
    }

    @ViewBuilder private var contents: some View {
        if state.pendingID != nil {
            EmptyView()
        } else if let preparation {
            Text(preparation.confirmation).checklistFont(.callout)
            Button("Choose another Epic") { self.preparation = nil }.disabled(state.running)
        } else {
            currentEpic
            GroupEpicPicker(gateway: gateway, exclude: ticket.epic, selected: $selected)
                .disabled(state.running)
        }
    }

    @ViewBuilder private var currentEpic: some View {
        if let source {
            LabeledContent("Current Epic", value: source.title)
                .checklistFont(.callout)
        } else if let sourceIssue {
            Text(sourceIssue).foregroundStyle(Color.checklistSecondaryText)
            Button("Retry current Epic") { Task { await loadSource() } }
        } else if ticket.epic != nil {
            ProgressView("Loading current Epic")
        } else {
            Text("This ticket needs a primary Epic.").foregroundStyle(Color.checklistSecondaryText)
        }
    }

    private var footer: some View {
        GroupMutationFooter(state: state, action: preparation?.title ?? "Review move",
                            valid: selected != nil && (ticket.epic == nil || source != nil), clearDraft: false,
                            submit: next, onCommitted: { _ in refresh() })
    }

    private func next() async -> WatchID? {
        if let preparation { return await state.submit { preparation.command } }
        guard state.canSubmit, let selected else { return nil }
        do { preparation = try PreparedMembership.move(ticket, from: source, to: selected) }
        catch { state.report(error) }
        return nil
    }

    private func loadSource() async {
        guard let epic = ticket.epic else { return }
        sourceIssue = nil
        do { source = try await gateway.group(.epic, epic.id) }
        catch is CancellationError {
        } catch { sourceIssue = GroupOperationError.message(error) }
    }
}

private struct GroupEpicPicker: View {
    let gateway: GroupGateway
    let exclude: WatchID?
    @Binding var selected: GroupRecord?

    @State private var epics: [GroupRecord] = []
    @State private var next: String?
    @State private var issue: String?
    @State private var loading = true

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            rows
            details
        }
        .task { await load(nil) }
    }

    private var rows: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.compact) {
                ForEach(epics, id: \.id) { epic in row(epic) }
            }
        }
        .frame(height: 156)
        .checklistCard(padding: Spacing.control)
    }

    private func row(_ epic: GroupRecord) -> some View {
        Button {
            selected = epic
        } label: {
            HStack {
                let title = [epic.value.text("key"), epic.title].compactMap { $0 }.joined(separator: " · ")
                Text(title).checklistFont(.body)
                Spacer()
                if selected?.id == epic.id { Image(systemName: "checkmark").accessibilityHidden(true) }
            }
            .padding(Spacing.compact)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected?.id == epic.id ? .isSelected : [])
    }

    @ViewBuilder private var details: some View {
        if loading { ProgressView("Loading Epics") }
        else if let issue {
            Text(issue).foregroundStyle(Color.checklistSecondaryText)
            Button("Retry Epics") { Task { await load(next) } }
        } else if let next {
            Button("Load more Epics") { Task { await load(next) } }
        } else if epics.isEmpty {
            Text("No replacement Epic is available in this project.")
                .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
        }
    }

    private func load(_ cursor: String?) async {
        loading = true
        issue = nil
        defer { loading = false }
        do {
            let page = try await gateway.epics(cursor: cursor)
            try Task.checkCancellation()
            if page.reset || cursor == nil { epics = []; selected = nil }
            var ids = Set(epics.map(\.id))
            let visible = page.rows.filter { !$0.archived && $0.id != exclude && ids.insert($0.id).inserted }
            epics.append(contentsOf: visible)
            guard cursor == nil || cursor.opaqueID != page.next.opaqueID else { throw ClientError.invalidResponse }
            next = page.next
        } catch is CancellationError {
        } catch { issue = GroupOperationError.message(error) }
    }
}
