import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct OverviewGroupDetail: View {
    let group: OverviewGroup
    let scope: DashboardScope
    let since: Date
    let links: Links

    @State private var page: DashboardRead<DashboardWorkspacePage>?
    @State private var cursor: String?
    @State private var loaded: Read?
    @State private var refreshID = UUID()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            Button("Overview", systemImage: "chevron.left", action: links.close).buttonStyle(.link)
            if group != .projectCounts {
                Text(group.title).checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
            }
            contents
        }
        .task(id: read) { await load() }
    }

    private var read: Read {
        .init(scope: scope.stamp, invalidation: scope.invalidation, cursor: cursor.opaqueID,
              refresh: refreshID, since: group == .completion ? since : nil)
    }

    @ViewBuilder private var contents: some View {
        if loaded != read {
            ProgressView("Loading page…")
        } else {
            switch page {
            case .none, .reset: ProgressView("Loading page…")
            case .empty: Text(group.emptyMessage).foregroundStyle(Color.checklistSecondaryText)
            case .failed(let issue): DashboardReadFailure(issue: issue, retry: { refreshID = UUID() })
            case .loaded(let value): rows(value)
            }
        }
    }

    private func rows(_ value: DashboardWorkspacePage) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text("\(value.rows.count.formatted()) shown · \(value.total.formatted()) matching")
                .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            if group == .projectCounts {
                OverviewProjectCards(projects: scope.projects, counts: value, open: links.openProject)
            } else {
                OverviewGroupRows(group: group, rows: value.rows, openTicket: links.openTicket, projectName: projectName)
            }
            DashboardPagination(previous: move(value.previous), next: move(value.next))
            if group == .completion, value.next == nil, value.total > 0 {
                Button("Clear", action: links.clearDigest).buttonStyle(.link)
            }
        }
    }

    private func move(_ cursor: String?) -> (() -> Void)? {
        cursor.map { token in { self.cursor = token } }
    }

    private func projectName(_ project: String) -> String? {
        scope.projects.first { $0.id.project.opaqueID == project.opaqueID }?.title
    }

    private func load() async {
        let request = read
        if let loaded, cursor != nil, !loaded.scopeIsCurrent(request) {
            cursor = nil
            return
        }
        if case .empty = page, loaded?.scope == request.scope, loaded?.refresh == request.refresh {
            loaded = request
            return
        }
        let result = await group.read(scope: scope, since: since, cursor: cursor)
        guard !Task.isCancelled, read == request else { return }
        page = result
        loaded = request
        if case .reset = result { cursor = nil }
    }

    struct Links {
        let openTicket: (WatchID) -> Void
        let openProject: (WatchID?) -> Void
        let clearDigest: () -> Void
        let close: () -> Void
    }
}

private extension OverviewGroupDetail {
    struct Read: Equatable {
        let scope: DashboardScope.Stamp
        let invalidation: UUID
        let cursor: OpaqueID?
        let refresh: UUID
        let since: Date?

        func scopeIsCurrent(_ other: Self) -> Bool {
            scope == other.scope && invalidation == other.invalidation && since == other.since
        }
    }
}
