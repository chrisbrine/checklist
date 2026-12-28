import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct OwnerInboxLink: Equatable, Sendable {
    package enum Arrival: Equatable, Sendable {
        /// `requests`: the open requests from the start, without a selection or a search.
        case requests, tickets, row(RequestTarget)
        case filtered(project: OpaqueID?, query: String)
    }

    package let target: OwnerInboxTarget?
    package let arrival: Arrival?
    private let activation = UUID()

    public init(target: OwnerInboxTarget) { self.target = target; arrival = nil }
    package init(arrival: Arrival) { target = nil; self.arrival = arrival }

    var query: String {
        if case .filtered(_, let text) = arrival { return text }
        return ""
    }

    func includes(_ entry: InboxEntry, visible: Set<OpaqueID>?) -> Bool {
        guard case .filtered(let project?, _) = arrival else { return true }
        return entry.id.project.opaqueID == project && visible?.contains(project) == true
    }
}

package struct CurrentOwnerRequest: PreferenceKey {
    package static var defaultValue: RequestTarget? { nil }
    package static func reduce(value: inout RequestTarget?, nextValue: () -> RequestTarget?) {
        value = nextValue() ?? value
    }
}

public extension EnvironmentValues {
    @Entry var ownerInboxLink: OwnerInboxLink? = nil
}

public struct OwnerInboxView: View {
    let model: OwnerInboxModel
    let client: ChecklistClient
    let visibleProjects: Set<OpaqueID>?
    let openTicket: (WatchID) -> Void
    let openProject: (String) -> Void
    @State private var selected: InboxEntry?
    @State private var linked: InboxEntry.ID?
    @State private var linkIssue: String?
    @Environment(\.ownerInboxLink) private var link
    @State private var showTickets = false
    @State private var rowTarget: RequestTarget?
    @FocusState private var searchFocused: Bool

    public init(
        model: OwnerInboxModel, client: ChecklistClient, visibleProjects: Set<OpaqueID>?,
        openTicket: @escaping (WatchID) -> Void, openProject: @escaping (String) -> Void
    ) {
        self.model = model
        self.client = client
        self.visibleProjects = visibleProjects
        self.openTicket = openTicket
        self.openProject = openProject
    }

    public var body: some View {
        OwnerInboxLayout(count: model.count, hasDetail: selection != nil, refresh: model.invalidate) {
            VStack(alignment: .leading, spacing: Spacing.group) {
                OwnerInboxSectionPicker(showTickets: $showTickets)
                if let linkIssue { Text(linkIssue).padding(.horizontal, Spacing.page) }
                if showTickets {
                    OwnerTicketsView(client: client, visible: visibleProjects, revoked: model.revokedProjects, namespace: model.namespace,
                                     open: openTicket)
                        .id(model.refreshID)
                        .id(model.revokedProjects)
                        .padding(.horizontal, Spacing.page)
                } else { inboxList }
            }
        } detail: {
            if let selection { detail(for: selection) }
        }
        .preference(key: CurrentOwnerRequest.self, value: currentRequest)
        .onAppear { model.setOpen(true) }
        .onChange(of: model.revokedProjects, discardInvisibleSelection)
        .onChange(of: model.scopeRefused, discardInvisibleSelection)
        .onChange(of: model.entries, discardInvisibleSelection)
        .onChange(of: model.loading, discardInvisibleSelection)
        .onChange(of: visibleProjects, discardInvisibleSelection)
        .onChange(of: showTickets) { _, show in if show { selected = nil } }
        .task(id: link) { await followLink() }
        .toolbar {
            Button("Find", systemImage: "magnifyingglass") { searchFocused = true }
                .keyboardShortcut("f", modifiers: .command)
                .disabled(showTickets)
        }
    }

    private var currentRequest: RequestTarget? {
        guard let selection, [.request, .review].contains(selection.id.kind) else { return nil }
        return RequestTarget(selection)
    }

    private var focusRow: InboxEntry.ID? {
        guard let rowTarget, currentRequest == nil else { return nil }
        return model.entries.first {
            let item = RequestTarget($0)
            return item.project == rowTarget.project && item.request == rowTarget.request && allows($0)
        }?.id
    }

    private func followLink() async {
        guard let link else { return }
        selected = nil
        rowTarget = nil
        showTickets = link.arrival == .tickets
        linked = nil
        model.search(link.query)
        model.select(.open)
        linkIssue = nil
        if case .row(let row) = link.arrival {
            rowTarget = row
            await model.reach(row, using: client)
        }
        guard let target = link.target else { return }
        await open(target)
    }

    private func open(_ target: OwnerInboxTarget) async {
        do {
            if let target = target.requestTarget {
                try await openRequest(target)
                return
            }
            if target.id.kind == .review {
                linkIssue = "Open the request from the list."
                return
            }
            let entry = try await OwnerInboxPage.exact(client, id: target.id, status: .open, namespace: model.namespace)
            try Task.checkCancellation()
            guard allows(entry) else { throw WatchIssue.denied }
            if !model.entries.contains(where: { $0.id == entry.id }) { model.invalidate() }
            selected = entry
        } catch {
            if !Task.isCancelled { linkIssue = "This request is no longer available." }
        }
    }

    private func openRequest(_ target: RequestTarget) async throws {
        guard visibleProjects?.contains(target.project) == true else { throw WatchIssue.denied }
        let row = try await OwnerReadNamespace.$current.withValue(model.namespace) { try await target.record(client) }
        let item = try target.entry(row)
        try Task.checkCancellation()
        guard allows(item), visibleProjects?.contains(target.project) == true else { throw WatchIssue.denied }
        if let review = target.review, review != row["review_request_id"].string.opaqueID {
            linkIssue = "This request changed since the alert."
        }
        model.select(item.status)
        linked = item.id
        selected = item
    }

    private var selection: InboxEntry? {
        selected.flatMap { allows($0) && (linked == $0.id || model.keepsSelection($0)) ? $0 : nil }
    }

    private var inboxList: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            searchField
            queue
        }
        .padding(.horizontal, Spacing.page)
    }

    private var searchField: some View {
        HStack(spacing: Spacing.tight) {
            TextField("Search Human Requests", text: Binding(get: { model.searchText }, set: model.search))
                .textFieldStyle(.roundedBorder).focused($searchFocused)
            if !model.searchText.isEmpty {
                Button("Clear search", systemImage: "xmark.circle.fill") { model.search(""); searchFocused = true }
                    .labelStyle(.iconOnly).buttonStyle(.borderless)
            }
        }
    }

    private var queue: some View {
        OwnerInboxQueue(status: Binding(get: { model.status }, set: selectStatus),
                        entries: model.entries.filter(allows), history: model.mediaHistory.filter(allows),
                        selected: selection?.id) { linked = nil; rowTarget = nil; selected = $0 }
            .environment(\.ownerFocusRow, focusRow)
            .safeAreaInset(edge: .bottom, spacing: 0) {
                if model.next != nil { pagingButton }
            }
            .overlay { emptyState }
            .safeAreaInset(edge: .top, spacing: 0) {
                if let issue = model.issue { OwnerIssueBanner(issue, retry: model.invalidate).padding(.bottom, Spacing.small) }
            }
    }

    private var pagingButton: some View {
        Button("Load more") { Task { try? await model.read(using: client, more: true) } }
            .disabled(model.loading)
            .padding(Spacing.control)
            .frame(maxWidth: .infinity)
            .background(.bar)
    }

    @ViewBuilder private var emptyState: some View {
        if model.entries.filter(allows).isEmpty && model.mediaHistory.filter(allows).isEmpty {
            if model.loading {
                ProgressView("Loading Needs You…")
            } else if model.issue == nil && model.next == nil {
                if model.searchTerm != nil { Text("No matching requests").foregroundStyle(.secondary) }
                else { OwnerInboxEmptyState(title: model.status.emptyTitle, showsDetail: model.status == .open) }
            }
        }
    }

    private func detail(for entry: InboxEntry) -> some View {
        OwnerInboxDetail(entry: entry, close: { selected = nil }) {
            entryLinks(entry)
        } content: {
            switch entry.id.kind {
            case .request, .review:
                OwnerRequestView(entry: entry, client: client,
                                 openProject: { _ = entry.id.project.map(openProject) },
                                 move: { move(from: entry, by: $0) }) { handleRequestSend(entry: entry, leftQueue: $0) }
            case .approval:
                OwnerApprovalView(entry: entry, client: client, didSend: model.invalidate)
            case .media:
                OwnerMediaView(entry: entry, client: client, didSend: model.invalidate)
            }
        }
        .environment(\.ownerInboxReadNamespace, model.namespace)
        .id(entry.id)
    }

    @ViewBuilder private func entryLinks(_ entry: InboxEntry) -> some View {
        if let project = entry.id.project {
            projectLinks(entry, project: project)
        }
    }

    private func projectLinks(_ entry: InboxEntry, project: String) -> some View {
        HStack(spacing: Spacing.row) {
            Button(entry.projectName) { openProject(project) }
            if let task = entry.taskID {
                Button(entry.ticketKey ?? "Open ticket") { openTicket(WatchID(project, task)) }
            }
        }
        .buttonStyle(.link)
        .checklistFont(.micro)
    }

    private func allows(_ entry: InboxEntry) -> Bool {
        guard !model.scopeRefused, model.allows(entry), link?.includes(entry, visible: visibleProjects) != false else { return false }
        if linked == entry.id || (entry.id.kind == .media && entry.status == .answered) {
            return entry.id.project.opaqueID.map { visibleProjects?.contains($0) == true } == true
        }
        return true
    }

    private func move(from entry: InboxEntry, by step: Int) {
        let rows = model.entries.filter { allows($0) && [.request, .review].contains($0.id.kind) }
        guard let index = rows.firstIndex(where: { $0.id == entry.id }), rows.indices.contains(index + step) else { return }
        linked = nil
        selected = rows[index + step]
    }

    private func selectStatus(_ status: InboxStatus) {
        guard model.status != status else { return }
        selected = nil
        model.select(status)
    }

    private func handleRequestSend(entry: InboxEntry, leftQueue: Bool) {
        if leftQueue, selected?.id == entry.id { selected = nil }
        model.invalidate()
    }

    private func discardInvisibleSelection() {
        if selection == nil { selected = nil }
    }
}
