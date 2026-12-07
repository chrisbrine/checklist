import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct OverviewGroupDetail: View {
    let group: OverviewGroup
    let scope: DashboardScope
    let since: Date
    let openTicket: (WatchID) -> Void
    let close: () -> Void

    @State private var page: WatchLoad<DashboardWorkspacePage> = .loading
    @State private var cursor: String?
    @State private var loaded: Read?
    @State private var refreshID = UUID()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            Button("Overview", systemImage: "chevron.left", action: close).buttonStyle(.link)
            Text(group.title).checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
            contents
        }
        .task(id: read) { await load() }
    }

    private var read: Read {
        .init(scope: scope.stamp, invalidation: scope.invalidation, cursor: cursor.opaqueID, refresh: refreshID)
    }

    @ViewBuilder private var contents: some View {
        if loaded != read {
            ProgressView("Loading page…")
        } else {
            switch page {
            case .loading: ProgressView("Loading page…")
            case .failed(let issue): DashboardReadFailure(issue: issue, retry: { refreshID = UUID() })
            case .loaded(let value): rows(value)
            }
        }
    }

    private func rows(_ value: DashboardWorkspacePage) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text("\(value.rows.count.formatted()) shown · \(value.total.formatted()) matching")
                .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            OverviewGroupRows(group: group, rows: value.rows, openTicket: openTicket, projectName: projectName)
            DashboardPagination(previous: move(value.previous), next: move(value.next))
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
        do {
            var query = DashboardWorkspaceRequest(surface: group.rawValue, project: scope.project?.project)
            query.cursor = cursor
            query.limit = 50
            if group == .completion { query.since = OverviewDigest.wireTime(since) }
            let value = try await scope.read(query.query(generation: scope.generation)).decode(WatchValue.self)
            guard !Task.isCancelled, read == request else { return }
            page = .loaded(try DashboardWorkspacePage(value, surface: group.rawValue, allowed: scope.allowed))
            loaded = request
        } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            if !Task.isCancelled, read == request { cursor = nil }
        } catch {
            guard !Task.isCancelled, read == request else { return }
            page = .failed(WatchIssue(error))
            loaded = request
        }
    }
}

private extension OverviewGroupDetail {
    struct Read: Equatable {
        let scope: DashboardScope.Stamp
        let invalidation: UUID
        let cursor: OpaqueID?
        let refresh: UUID

        func scopeIsCurrent(_ other: Self) -> Bool {
            scope == other.scope && invalidation == other.invalidation
        }
    }
}
