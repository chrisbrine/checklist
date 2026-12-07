import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct ActivityView: View {
    let watcher: WatchModel
    @State private var project: WatchID?
    @State private var search = ""
    @State private var response: ActivityResponse?
    @State private var loaded: Read?
    @State private var position = ActivityPosition()
    @State private var refreshID = UUID()
    @State private var windowID = UUID()

    package init(watcher: WatchModel, project: WatchID? = nil) {
        self.watcher = watcher
        _project = State(initialValue: project)
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            header
            contents
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
        .padding(Spacing.page)
        .task(id: read) { await load() }
    }

    private var scope: DashboardScope? {
        DashboardScope(watcher: watcher, project: project, windowID: windowID, allowArchived: true)
    }

    private var read: Read {
        .init(scope: scope?.stamp, term: term.opaqueID, invalidation: watcher.invalidationID, refresh: refreshID,
              cursor: position.cursor.opaqueID)
    }

    private var term: String { search.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var header: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            HStack(alignment: .firstTextBaseline) {
                Text("Activity").checklistFont(.pageTitle).accessibilityAddTraits(.isHeader)
                Spacer()
                Button("Refresh", systemImage: "arrow.clockwise", action: refresh)
                    .labelStyle(.iconOnly)
                    .disabled(scope == nil)
                DashboardProjectPicker(title: "Project", watcher: watcher, selected: $project, archived: true)
                    .frame(maxWidth: 220)
            }
            DashboardSearchField(prompt: "Search events and reasons", text: $search)
        }
    }

    @ViewBuilder private var contents: some View {
        if scope == nil {
            Text(watcher.status == .current ? "Project unavailable" : WatchIssue.stale.title)
                .foregroundStyle(Color.checklistSecondaryText)
        } else if loaded != read {
            ProgressView("Loading Activity…")
        } else {
            result
        }
    }

    @ViewBuilder private var result: some View {
        switch response {
        case .none, .reset: ProgressView("Loading Activity…")
        case .empty: Text("No matching activity").foregroundStyle(Color.checklistSecondaryText)
        case .needsProject:
            Text("Select a project to view its record history. The all-project timeline is unavailable on this server.")
                .foregroundStyle(Color.checklistSecondaryText)
        case .failed(let issue): DashboardReadFailure(issue: issue, retry: retry)
        case .loaded(let page): ActivityTimeline(page: page, search: search, projects: scope?.projects ?? [],
                                                  previous: previous(page), next: next(page))
        }
    }

    private func load() async {
        guard let scope else { return }
        let request = read
        if let loaded, !loaded.sameQuery(as: request), !position.isInitial {
            position = ActivityPosition()
            return
        }
        if case .empty = response, loaded?.sameEndpoint(as: request) == true {
            loaded = request
            return
        }
        if loaded?.term != request.term, !term.isEmpty {
            try? await Task.sleep(for: .milliseconds(220))
            guard !Task.isCancelled, read == request else { return }
        }
        let answer = await ActivityResponse.read(scope: scope, text: term, token: position.cursor,
                                                 history: position.history)
        guard !Task.isCancelled, read == request else { return }
        response = answer
        loaded = request
        if case .reset = answer { position = ActivityPosition() }
    }

    private func refresh() {
        position = ActivityPosition()
        retry()
    }

    private func retry() { refreshID = UUID() }

    private func previous(_ page: ActivityPage) -> (() -> Void)? {
        if page.recordHistoryOnly {
            guard !position.past.isEmpty else { return nil }
            return { position.back() }
        }
        return page.previous.map { token in { position = ActivityPosition(cursor: token) } }
    }

    private func next(_ page: ActivityPage) -> (() -> Void)? {
        page.next.map { token in { position.advance(to: token, history: page.recordHistoryOnly) } }
    }
}

private extension ActivityView {
    struct Read: Equatable {
        let scope: DashboardScope.Stamp?
        let term: OpaqueID
        let invalidation: UUID
        let refresh: UUID
        let cursor: OpaqueID?

        func sameQuery(as other: Self) -> Bool {
            scope == other.scope && term == other.term && invalidation == other.invalidation
        }

        func sameEndpoint(as other: Self) -> Bool {
            scope == other.scope && refresh == other.refresh
        }
    }
}

private struct ActivityPosition {
    var cursor: String?
    var past: [String?] = []
    var history = false

    var isInitial: Bool { cursor == nil && !history }

    mutating func advance(to token: String, history: Bool) {
        guard cursor.opaqueID != token.opaqueID else { return }
        if history { past.append(cursor) }
        self.history = history
        cursor = token
    }

    mutating func back() {
        if let previous = past.popLast() { cursor = previous }
    }
}
