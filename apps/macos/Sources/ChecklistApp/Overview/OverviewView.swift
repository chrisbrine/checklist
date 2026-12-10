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
    @State private var summary: DashboardRead<OverviewSummary>?
    @State private var insights: DashboardRead<OverviewGroups>?
    @State private var insightsRead: Read?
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
        .onChange(of: scope?.stamp) { request = nil; resetResults() }
        .sheet(item: $request, content: requestPreview)
    }

    private var scope: DashboardScope? { DashboardScope(watcher: watcher, project: project, windowID: windowID) }
    private var read: Read {
        Read(scope: scope?.stamp, invalidation: watcher.invalidationID, refresh: refreshID,
             term: term.opaqueID, cursor: cursor.opaqueID)
    }

    private var term: String { search.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var searching: Bool { !term.isEmpty }
    private var groups: OverviewGroups? {
        guard insightsRead?.scope == read.scope, case .loaded(let groups) = insights else { return nil }
        return groups
    }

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
        if let scope {
            scopedContent(scope)
        } else {
            Text(watcher.status == .current ? "Project unavailable" : WatchIssue.stale.title)
                .foregroundStyle(Color.checklistSecondaryText)
        }
    }

    @ViewBuilder private func scopedContent(_ scope: DashboardScope) -> some View {
        if let focused, let visit, insightsRead?.scope == scope.stamp {
            OverviewGroupDetail(group: focused, scope: scope, since: visit.since,
                                links: .init(openTicket: openScopedTicket, openProject: openProject,
                                             clearDigest: clearDigest, close: closeFocus))
                .id(focused)
        } else {
            if !searching {
                OverviewProjectCards(projects: scope.projects, counts: groups?.pages[.projectCounts], open: openProject,
                                     showAll: { focused = .projectCounts })
            }
            if summaryRead?.scope == read.scope && summaryRead?.term == read.term { overviewSummary }
            else { ProgressView("Loading tickets…") }
            if !searching { overviewInsights }
        }
    }

    private var activeProjects: [WatchRow] {
        (watcher.projects.value ?? []).filter { $0.value["archived"].bool != true }
    }

    @ViewBuilder private var overviewSummary: some View {
        switch summary {
        case .none, .reset: ProgressView("Loading tickets…")
        case .empty:
            Text(searching ? "No matching tickets" : "No open requests").foregroundStyle(Color.checklistSecondaryText)
        case .failed(let issue): DashboardReadFailure(issue: issue, retry: refresh)
        case .loaded(let summary):
            OverviewSummarySections(summary: summary, exactAttention: groups?.hasAttention == true,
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
        if insightsRead?.scope != read.scope {
            ProgressView("Loading work and review summaries…")
        } else {
            switch insights {
            case .none, .reset: ProgressView("Loading work and review summaries…")
            case .failed(let issue): DashboardReadFailure(issue: issue, retry: refresh)
            case .empty, .loaded:
                OverviewInsightsSections(groups: groups ?? .empty, openTicket: openScopedTicket, focus: { focused = $0 },
                                         clearDigest: clearDigest, projectName: projectName)
            }
        }
    }

    private func load() async {
        guard let scope else { return }
        let request = read
        if cursor != nil, let summaryRead, !summaryRead.sameSearch(as: request) {
            cursor = nil
            return
        }
        if searching {
            if summaryRead?.term != request.term { try? await Task.sleep(for: .milliseconds(220)) }
            guard !Task.isCancelled, read == request else { return }
            await loadSummary(scope, request: request)
        } else {
            async let summary: Void = loadSummary(scope, request: request)
            await loadInsights(scope, request: request)
            await summary
        }
    }

    private func loadSummary(_ scope: DashboardScope, request: Read) async {
        if case .empty = summary, summaryRead?.sameEndpoint(as: request) == true {
            summaryRead = request
            return
        }
        let result = await OverviewSummary.read(scope: scope, text: term, cursor: cursor)
        guard !Task.isCancelled, read == request else { return }
        summary = result
        summaryRead = request
        if case .reset = result { cursor = nil }
    }

    private func loadInsights(_ scope: DashboardScope, request: Read) async {
        if case .empty = insights, insightsRead?.sameEndpoint(as: request) == true {
            insightsRead = request
            return
        }
        do {
            let key = try await OverviewDigest.key(scope: scope.client.currentScope(), project: scope.project?.project)
            guard !Task.isCancelled, read == request else { return }
            let visit = visit.flatMap { $0.key == key ? $0 : nil }
                ?? Visit(key: key, saved: defaults.object(forKey: key) as? Date)
            self.visit = visit
            let result = await OverviewGroups.read(scope: scope, since: visit.since)
            guard !Task.isCancelled, read == request else { return }
            insights = result
            insightsRead = request
            recordVisit(result)
        } catch {
            guard !Task.isCancelled, read == request else { return }
            insights = .failed(WatchIssue(error))
            insightsRead = request
        }
    }

    private func selectRequest(_ id: WatchID) {
        guard let scope, summaryRead?.scope == read.scope, scope.allowed.contains(id.project.opaqueID) else { return }
        request = RequestSelection(id: id)
    }

    @ViewBuilder private func requestPreview(_ selection: RequestSelection) -> some View {
        if let scope, scope.allowed.contains(selection.id.project.opaqueID) {
            OverviewRequestPreview(request: selection.id, scope: scope) {
                openNeedsYou(selection.id)
            }
        }
    }

    private func projectName(_ project: String) -> String? {
        activeProjects.first { $0.id.project.opaqueID == project.opaqueID }?.title
    }

    private func openScopedTicket(_ id: WatchID) {
        guard let scope, scope.allowed.contains(id.project.opaqueID) else { return }
        openTicket(id)
    }

    private func recordVisit(_ result: DashboardRead<OverviewGroups>) {
        guard case .loaded(let groups) = result, let page = groups.pages[.completion], page.next == nil,
              let visit, page.rows.count == page.total else { return }
        let current = defaults.object(forKey: visit.key) as? Date
        defaults.set(max(current ?? .distantPast, visit.entered), forKey: visit.key)
    }

    private func clearDigest() {
        guard let visit, let scope, insightsRead?.scope == scope.stamp else { return }
        let cleared = Visit(key: visit.key, saved: .now)
        let current = defaults.object(forKey: visit.key) as? Date
        defaults.set(max(current ?? .distantPast, cleared.since), forKey: visit.key)
        self.visit = cleared
        focused = nil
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
            scope == other.scope && term == other.term
        }

        func sameEndpoint(as other: Self) -> Bool {
            scope == other.scope && refresh == other.refresh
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
