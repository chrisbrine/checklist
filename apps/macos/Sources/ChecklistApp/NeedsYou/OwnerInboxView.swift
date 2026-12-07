import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct OwnerInboxLink: Equatable, Sendable {
    let target: OwnerInboxTarget
    private let activation = UUID()

    public init(target: OwnerInboxTarget) { self.target = target }
}

public extension EnvironmentValues {
    @Entry var ownerInboxLink: OwnerInboxLink? = nil
}

extension EnvironmentValues {
    @Entry var ownerInboxReadNamespace: String? = nil
}

public struct OwnerInboxView: View {
    let model: OwnerInboxModel
    let client: ChecklistClient
    let visibleProjects: Set<OpaqueID>?
    let openTicket: (WatchID) -> Void
    let openProject: (String) -> Void
    @State private var selected: InboxEntry?
    @State private var linkIssue: String?
    @Environment(\.ownerInboxLink) private var link
    @State private var showTickets = false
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
        .onAppear { model.setOpen(true) }
        .onChange(of: model.revokedProjects, discardInvisibleSelection)
        .onChange(of: model.scopeRefused, discardInvisibleSelection)
        .onChange(of: visibleProjects, discardInvisibleSelection)
        .onChange(of: showTickets) { _, show in if show { selected = nil } }
        .task(id: link) { await followLink() }
        .toolbar {
            Button("Find", systemImage: "magnifyingglass") { searchFocused = true }
                .keyboardShortcut("f", modifiers: .command)
                .disabled(showTickets)
        }
    }

    private func followLink() async {
        guard let link else { return }
        selected = nil
        showTickets = false
        model.select(.open)
        linkIssue = nil
        do {
            let entry = try await OwnerInboxPage.exact(client, id: link.target.id, status: .open, namespace: model.namespace)
            try Task.checkCancellation()
            guard allows(entry) else { throw WatchIssue.denied }
            selected = entry
        } catch {
            if !Task.isCancelled { linkIssue = "This Needs You item is unavailable." }
        }
    }

    private var selection: InboxEntry? { selected.flatMap { allows($0) ? $0 : nil } }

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
                        selected: selection?.id) { selected = $0 }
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
        if model.entries.isEmpty && model.mediaHistory.filter(allows).isEmpty {
            if model.loading {
                ProgressView("Loading Needs You…")
            } else if model.issue == nil {
                if model.searchTerm != nil { Text("No matching requests").foregroundStyle(.secondary) }
                else { OwnerInboxEmptyState(status: model.status) }
            }
        }
    }

    private func detail(for entry: InboxEntry) -> some View {
        OwnerInboxDetail(entry: entry, close: { selected = nil }) {
            entryLinks(entry)
        } content: {
            switch entry.id.kind {
            case .request, .review:
                OwnerRequestView(entry: entry, client: client, didSend: model.invalidate)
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
        guard !model.scopeRefused, model.allows(entry) else { return false }
        if entry.id.kind == .media, entry.status == .answered {
            return entry.id.project.opaqueID.map { visibleProjects?.contains($0) == true } == true
        }
        return true
    }

    private func selectStatus(_ status: InboxStatus) {
        guard model.status != status else { return }
        selected = nil
        model.select(status)
    }

    private func discardInvisibleSelection() {
        if selection == nil { selected = nil }
    }
}

struct OwnerInboxSectionPicker: View {
    @Binding var showTickets: Bool
    var body: some View {
        Picker("Needs You view", selection: $showTickets) {
            Text("Requests").tag(false)
            Text("Your Tickets").tag(true)
        }
        .labelsHidden().pickerStyle(.segmented).padding(.horizontal, Spacing.page)
    }
}

struct OwnerInboxLayout<Queue: View, Detail: View>: View {
    let count: Int?
    let hasDetail: Bool
    let refresh: () -> Void
    @ViewBuilder let queue: () -> Queue
    @ViewBuilder let detail: () -> Detail

    var body: some View {
        GeometryReader { geometry in panes(width: geometry.size.width) }
    }

    private func panes(width: CGFloat) -> some View {
        let split = hasDetail && width >= 920
        return ZStack(alignment: .topTrailing) {
            workspace
                .frame(maxWidth: split ? 385 : .infinity, maxHeight: .infinity)
                .frame(maxWidth: .infinity, alignment: .leading)
                .opacity(hasDetail && !split ? 0 : 1)
                .disabled(hasDetail && !split)
                .accessibilityHidden(hasDetail && !split)
            if hasDetail { detailPane(width: split ? width - 385 : width, divided: split) }
        }
    }

    private func detailPane(width: CGFloat, divided: Bool) -> some View {
        detail()
            .frame(width: width)
            .frame(maxHeight: .infinity)
            .background(.regularMaterial)
            .background(.background)
            .overlay(alignment: .leading) {
                if divided {
                    Rectangle().fill(Color(nsColor: .separatorColor)).frame(width: 1)
                        .accessibilityHidden(true)
                }
            }
    }

    private var workspace: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            HStack(alignment: .firstTextBaseline, spacing: Spacing.control) {
                Text("Needs You")
                    .checklistFont(.pageTitle)
                    .accessibilityAddTraits(.isHeader)
                if let count {
                    Text(count.formatted()).checklistFont(.captionEmphasis).monospacedDigit()
                        .foregroundStyle(Color.checklistSecondaryText)
                        .accessibilityLabel("\(count) actionable")
                }
                Spacer()
                Button("Refresh Needs You", systemImage: "arrow.clockwise", action: refresh)
                    .labelStyle(.iconOnly).help("Refresh Needs You")
            }
            .padding(.horizontal, Spacing.page)
            queue()
        }
        .padding(.top, Spacing.page)
    }
}

struct OwnerInboxQueue: View {
    @Binding var status: InboxStatus
    let entries: [InboxEntry]
    let history: [InboxEntry]
    let selected: InboxEntry.ID?
    let select: (InboxEntry) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            filters
            ScrollView { rows }
        }
    }

    private var rows: some View {
        LazyVStack(alignment: .leading, spacing: Spacing.group) {
            group("Requests", rows: entries.filter { $0.id.kind == .request })
            group("Approvals", rows: entries.filter { $0.id.kind == .approval })
            group("Reviews", rows: entries.filter { $0.id.kind == .review || $0.id.kind == .media })
            group("Media decision receipts", rows: history)
        }
        .padding(.bottom, Spacing.page)
    }

    private var filters: some View {
        Picker("Inbox status", selection: $status) {
            ForEach(InboxStatus.allCases, id: \.self) { Text(label($0.rawValue)).tag($0) }
        }
        .pickerStyle(.segmented)
        .labelsHidden()
        .tint(.checklistAccent)
    }

    @ViewBuilder private func group(_ title: String, rows: [InboxEntry]) -> some View {
        if !rows.isEmpty {
            VStack(alignment: .leading, spacing: Spacing.small) {
                Text(title).checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
                ForEach(rows) { entry in row(entry) }
            }
        }
    }

    private func row(_ entry: InboxEntry) -> some View {
        Button { select(entry) } label: {
            OwnerInboxRow(entry: entry, selected: selected == entry.id)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected == entry.id ? .isSelected : [])
    }
}

private struct OwnerInboxRow: View {
    let entry: InboxEntry
    let selected: Bool

    var body: some View {
        HStack(alignment: .top, spacing: Spacing.control) {
            Image(systemName: entry.id.kind.symbol).foregroundStyle(Color.checklistAccentText)
            VStack(alignment: .leading, spacing: Spacing.tight) {
                Text(entry.title).checklistFont(.bodyStrong).foregroundStyle(.primary)
                    .fixedSize(horizontal: false, vertical: true)
                Text(metadata).checklistFont(.micro).foregroundStyle(Color.checklistSecondaryText)
                if entry.blocking {
                    Label("Blocking", systemImage: "exclamationmark.circle")
                        .checklistFont(.micro).foregroundStyle(Color.checklistSecondaryText)
                }
            }
            Spacer(minLength: Spacing.small)
            Image(systemName: "chevron.right")
                .checklistFont(.micro)
                .foregroundStyle(Color.checklistSecondaryText)
                .accessibilityHidden(true)
        }
        .padding(Spacing.control)
        .background(selected ? ChecklistSelection.ticket : Card.background,
                    in: RoundedRectangle(cornerRadius: Radius.medium))
        .contentShape(.rect)
    }

    private var metadata: String {
        [entry.projectName, entry.ticketKey, entry.requester].compactMap { $0 }.joined(separator: " · ")
    }
}

extension InboxEntry.Kind {
    var symbol: String {
        switch self {
        case .request: "bubble.left"
        case .approval: "checkmark.shield"
        case .review: "checkmark.bubble"
        case .media: "photo.on.rectangle"
        }
    }
}

private struct OwnerInboxEmptyState: View {
    let status: InboxStatus

    var body: some View {
        VStack(spacing: Spacing.small) {
            Image(systemName: "checkmark.bubble").checklistFont(.title)
            Text(title).checklistFont(.bodyStrong).accessibilityAddTraits(.isHeader)
            if status == .open {
                Text("Agent questions, file requests and approvals will appear here.")
                    .checklistFont(.callout)
            }
        }
        .foregroundStyle(Color.checklistSecondaryText)
        .multilineTextAlignment(.center)
        .padding(Spacing.page)
        .allowsHitTesting(false)
    }

    private var title: String {
        switch status {
        case .open: "You’re all caught up"
        case .snoozed: "No snoozed requests"
        case .answered: "No saved responses"
        }
    }
}
