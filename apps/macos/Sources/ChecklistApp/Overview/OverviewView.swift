import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct OverviewView: View {
    let watcher: WatchModel
    let openTicket: (WatchID) -> Void
    let openProject: (WatchID?) -> Void
    let openNeedsYou: (WatchID?) -> Void

    private let defaults: UserDefaults
    @State private var project: WatchID?
    @State private var search = ""
    @State private var cursor: String?
    @State private var summaryRead: Read?
    @State private var state: WatchLoad<OverviewSummary> = .loading
    @State private var insights = OverviewInsights.loading
    @State private var loadedScope: DashboardScope.Stamp?
    @State private var refreshed: Read?
    @State private var visit: Visit?
    @State private var focused: OverviewGroup?
    @State private var request: RequestSelection?
    @State private var refreshID = UUID()
    @State private var windowID = UUID()

    package init(watcher: WatchModel, openTicket: @escaping (WatchID) -> Void,
                 openProject: @escaping (WatchID?) -> Void, openNeedsYou: @escaping (WatchID?) -> Void,
                 defaults: UserDefaults = .standard) {
        self.watcher = watcher
        self.openTicket = openTicket
        self.openProject = openProject
        self.openNeedsYou = openNeedsYou
        self.defaults = defaults
    }

    package var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Spacing.section) {
                titleBar
                DashboardSearchField(prompt: "Search Overview", text: $search)
                content
            }
            .padding(Spacing.page)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .task(id: read) { await load() }
        .onChange(of: project) { resetResults() }
        .onChange(of: term) { resetResults() }
        .onChange(of: scope?.stamp) { request = nil }
        .sheet(item: $request, content: requestPreview)
    }

    private var scope: DashboardScope? { DashboardScope(watcher: watcher, project: project, windowID: windowID) }
    private var read: Read {
        Read(scope: scope?.stamp, invalidation: watcher.invalidationID, refresh: refreshID,
             term: term.opaqueID, cursor: cursor.opaqueID)
    }

    private var term: String { search.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var searching: Bool { !term.isEmpty }
    private var matchingSummary: Bool { summaryRead?.samePage(as: read) == true }

    private var titleBar: some View {
        HStack(alignment: .firstTextBaseline) {
            Text("Overview").checklistFont(.pageTitle).accessibilityAddTraits(.isHeader)
            Spacer()
            Button("Refresh", systemImage: "arrow.clockwise", action: refresh)
                .labelStyle(.iconOnly)
                .disabled(scope == nil)
            DashboardProjectPicker(title: "Project", watcher: watcher, selected: $project, archived: false)
                .frame(maxWidth: 220)
        }
    }

    @ViewBuilder private var content: some View {
        if let scope, loadedScope == scope.stamp {
            scopedContent(scope)
        } else if scope != nil {
            ProgressView("Loading Overview…")
        } else {
            Text(watcher.status == .current ? "Project unavailable" : WatchIssue.stale.title)
                .foregroundStyle(Color.checklistSecondaryText)
        }
    }

    @ViewBuilder private func scopedContent(_ scope: DashboardScope) -> some View {
        if let focused, let visit {
            OverviewGroupDetail(group: focused, scope: scope, since: visit.since,
                                openTicket: openScopedTicket, close: closeFocus)
                .id(focused)
        } else {
            if refreshed != read, state.value != nil {
                Text("Refreshing Overview…").checklistFont(.caption)
                    .foregroundStyle(Color.checklistSecondaryText)
            }
            if !searching {
                OverviewProjectCards(projects: activeProjects, selected: project,
                                     summary: matchingSummary ? state.value : nil, open: openProject)
            }
            if matchingSummary { overviewSummary }
            else { ProgressView("Loading tickets…") }
            if !searching { overviewInsights }
        }
    }

    private var activeProjects: [WatchRow] {
        (watcher.projects.value ?? []).filter { $0.value["archived"].bool != true }
    }

    @ViewBuilder private var overviewSummary: some View {
        switch state {
        case .loading: ProgressView("Loading tickets…")
        case .failed(let issue): DashboardReadFailure(issue: issue, retry: refresh)
        case .loaded(let summary):
            OverviewSummarySections(summary: summary, exactAttention: !searching && insights.hasAttention,
                                    links: summaryLinks, searchPage: searching ? searchPagination(summary) : nil)
        }
    }

    private func searchPagination(_ summary: OverviewSummary) -> DashboardPagination {
        DashboardPagination(previous: summary.previous.map { token in { cursor = token } },
                            next: summary.tickets.next.map { token in { cursor = token } })
    }

    private var summaryLinks: OverviewSummaryLinks {
        .init(openTicket: openScopedTicket, openAll: { openProject(project) }, openNeedsYou: { openNeedsYou(nil) },
              openRequest: selectRequest)
    }

    @ViewBuilder private var overviewInsights: some View {
        switch insights {
        case .loading: ProgressView("Loading work and review summaries…")
        case .unsupported:
            Text("Work, review, and completion summaries are unavailable on this server.")
                .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
        case .failed(let issue): DashboardReadFailure(issue: issue, retry: refresh)
        case .loaded(let groups):
            OverviewInsightsSections(groups: groups, openTicket: openScopedTicket, focus: { focused = $0 },
                                     clearDigest: clearDigest, projectName: projectName)
        }
    }

    private func load() async {
        guard let scope else { return }
        let request = read
        if cursor != nil, let summaryRead, !summaryRead.sameSearch(as: request) {
            cursor = nil
            return
        }
        if loadedScope != scope.stamp {
            state = .loading
            insights = .loading
            loadedScope = scope.stamp
        }
        if searching {
            try? await Task.sleep(for: .milliseconds(220))
            guard !Task.isCancelled, read == request else { return }
            await loadTicketPage(scope, request: request)
            if !Task.isCancelled, read == request { refreshed = request }
        } else {
            await loadOverview(scope, request: request)
        }
    }

    private func loadOverview(_ scope: DashboardScope, request: Read) async {
        async let supplementary = loadInsights(scope, request: request)
        await loadTicketPage(scope, request: request)
        let result = await supplementary
        guard !Task.isCancelled, read == request else { return }
        insights = result
        refreshed = request
        recordVisit(result)
    }

    private func loadTicketPage(_ scope: DashboardScope, request: Read) async {
        do {
            let query = try OverviewSummary.query(project: scope.project?.project, text: term, cursor: cursor,
                                                  generation: scope.generation)
            let value = try await scope.read(query).decode(WatchValue.self)
            guard !Task.isCancelled, read == request else { return }
            state = .loaded(try OverviewSummary(value, allowed: scope.allowed, project: scope.project?.project))
            summaryRead = request
        } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            if !Task.isCancelled, read == request { cursor = nil }
        } catch {
            guard !Task.isCancelled, read == request else { return }
            state = .failed(WatchIssue(error))
            summaryRead = request
        }
    }

    private func loadInsights(_ scope: DashboardScope, request: Read) async -> OverviewInsights {
        do {
            let key = try await OverviewDigest.key(scope: scope.client.currentScope(), project: scope.project?.project)
            try Task.checkCancellation()
            guard read == request else { return .loading }
            if visit?.key != key { visit = Visit(key: key, saved: defaults.object(forKey: key) as? Date) }
            var query = DashboardWorkspaceRequest(surface: "overview", project: scope.project?.project)
            query.since = visit.map { OverviewDigest.wireTime($0.since) }
            let value = try await scope.read(query.query(generation: scope.generation)).decode(WatchValue.self)
            return .loaded(try OverviewGroups(value, allowed: scope.allowed))
        } catch {
            return DashboardWorkspaceRequest.lacksSurface(error) ? .unsupported : .failed(WatchIssue(error))
        }
    }

    private func selectRequest(_ id: WatchID) {
        guard let scope, loadedScope == scope.stamp, scope.allowed.contains(id.project.opaqueID) else { return }
        request = RequestSelection(id: id)
    }

    @ViewBuilder private func requestPreview(_ selection: RequestSelection) -> some View {
        if let scope, loadedScope == scope.stamp, scope.allowed.contains(selection.id.project.opaqueID) {
            OverviewRequestPreview(request: selection.id, scope: scope) {
                openNeedsYou(selection.id)
            }
        }
    }

    private func projectName(_ project: String) -> String? {
        activeProjects.first { $0.id.project.opaqueID == project.opaqueID }?.title
    }

    private func openScopedTicket(_ id: WatchID) {
        guard let scope, scope.stamp == loadedScope, scope.allowed.contains(id.project.opaqueID) else { return }
        openTicket(id)
    }

    private func recordVisit(_ result: OverviewInsights) {
        guard case .loaded(let groups) = result, let page = groups.pages[.completion], page.next == nil,
              let visit, page.rows.count == page.total else { return }
        let current = defaults.object(forKey: visit.key) as? Date
        defaults.set(max(current ?? .distantPast, visit.entered), forKey: visit.key)
    }

    private func clearDigest() {
        guard let visit, case .loaded(let groups) = insights, let page = groups.pages[.completion],
              page.next == nil, page.rows.count == page.total, scope?.stamp == loadedScope,
              refreshed == read else { return }
        let cleared = Visit(key: visit.key, saved: .now)
        defaults.set(cleared.since, forKey: visit.key)
        self.visit = cleared
        refresh()
    }

    private func resetResults() {
        focused = nil
        cursor = nil
    }

    private func refresh() { refreshID = UUID() }
    private func closeFocus() { focused = nil }
}

private extension OverviewView {
    struct RequestSelection: Identifiable { let id: WatchID }

    struct Read: Equatable {
        let scope: DashboardScope.Stamp?
        let invalidation: UUID
        let refresh: UUID
        let term: OpaqueID
        let cursor: OpaqueID?

        func sameSearch(as other: Self) -> Bool {
            scope == other.scope && term == other.term && invalidation == other.invalidation
        }

        func samePage(as other: Self) -> Bool {
            scope == other.scope && term == other.term && cursor == other.cursor
        }
    }

    struct Visit {
        let key: String
        let since: Date
        let entered: Date

        init(key: String, saved: Date?) {
            self.key = key
            entered = .now
            since = OverviewDigest.baseline(saved, now: entered)
        }
    }
}

enum OverviewInsights: Sendable {
    case loading, unsupported, failed(WatchIssue), loaded(OverviewGroups)

    var hasAttention: Bool {
        if case .loaded(let groups) = self {
            return OverviewGroup.work.allSatisfy { groups.pages[$0] != nil } &&
                groups.pages[.review] != nil && groups.pages[.pickup] != nil
        }
        return false
    }
}
