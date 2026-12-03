import ChecklistTransport
import Foundation
import Observation

enum WatchLoad<Value> {
    case loading, loaded(Value), failed(WatchIssue)

    var value: Value? { if case .loaded(let value) = self { value } else { nil } }
    var isLoading: Bool { if case .loading = self { true } else { false } }
    var isStale: Bool { if case .failed(.stale) = self { true } else { false } }
}

@MainActor @Observable
final class WatchModel {
    private(set) var projects: WatchLoad<[WatchRow]> = .loading
    private(set) var tickets: WatchLoad<WatchTicketPage> = .loading
    private(set) var epics: WatchLoad<[WatchRow]> = .loading
    private(set) var detail: WatchLoad<WatchDetail> = .loading
    private(set) var navigation = WatchNavigation()
    private(set) var status: StreamStatus = .resynchronizing
    private(set) var selectedProject: WatchID?
    private(set) var tab = WatchTab.tickets
    private(set) var query = WatchQuery()
    private(set) var expandedTriages: Set<WatchID> = []
    private(set) var available = false
    private(set) var pageNotice: String?
    private(set) var epicNext: String?
    private(set) var epicPreviousAvailable = false

    @ObservationIgnored private(set) var client: ChecklistClient?
    @ObservationIgnored private var action: Task<Void, Never>?
    @ObservationIgnored private var selection = UUID()
    @ObservationIgnored private var listCursor: String?
    @ObservationIgnored private var epicCursors: [String] = []
    @ObservationIgnored private var deniedProjects: Set<OpaqueID> = []

    var detailPreviousAvailable: Bool { navigation.current?.cursors.isEmpty == false }
    var project: WatchRow? { projects.value?.first { $0.id == selectedProject } }
    var canRefresh: Bool { client != nil && (status == .current || status == .stale) }

    func reconcile(_ bootstrap: WorkspaceBootstrap?, changes: [ResourceInvalidation],
                   generation: ReconciliationGeneration, client: ChecklistClient) async throws {
        let replacing = self.client !== client
        let revoked = Set(changes.filter { ["grant_revoked", "scope_revoked"].contains($0.kind) }.compactMap { $0.projectID.opaqueID })
        try generation.publish {
            if replacing { detach(); self.client = client; deniedProjects = [] }
            if bootstrap != nil {
                deniedProjects = []
                clearPages()
            }
            if !revoked.isEmpty {
                deniedProjects.formUnion(revoked)
                concealRevoked()
            }
            available = true
        }

        let affected = Set(changes.compactMap { $0.projectID.opaqueID })
        let global = bootstrap != nil || changes.contains { $0.projectID == nil }
        let listingAffected = !revoked.isEmpty || (selectedProject.map { affected.contains($0.project.opaqueID) } ?? !affected.isEmpty)
        let detailAffected = navigation.current.map {
            affected.contains($0.destination.id.project.opaqueID) || (!revoked.isEmpty && detail.isLoading)
        } ?? false
        let projectsAffected = global || !revoked.isEmpty || changes.contains {
            ["project", "grant"].contains($0.entityKind ?? "")
        }
        guard global || listingAffected || detailAffected || projectsAffected else { return }
        // Avoid issuing another request for a projection still loading from a user action.
        // Revalidate after that action, so the stream advances on the later snapshot.
        await action?.value
        try Task.checkCancellation()
        try await load(projects: projectsAffected, listing: global || listingAffected,
                       detail: global || detailAffected, generation: generation)
    }

    func connectionStatus(_ status: StreamStatus?) {
        guard let status else { detach(); return }
        self.status = status
        if status == .revoked || status == .authenticationRequired {
            clearPages()
            selectedProject = nil
            query = WatchQuery()
            navigation.close(restoreFocus: false)
            projects = .failed(.denied)
            tickets = .failed(.denied)
            available = false
        }
        if status == .resynchronizing { clearPages() }
    }

    func detach() {
        client = nil
        available = false
        status = .resynchronizing
        selectedProject = nil
        tab = .tickets
        query = WatchQuery()
        expandedTriages = []
        navigation.close(restoreFocus: false)
        clearPages()
    }

    func selectProject(_ id: WatchID?, actualAssignee: String? = nil) {
        guard selectedProject != id || tab != .tickets || actualAssignee != nil else { return }
        selectedProject = id
        tab = .tickets
        expandedTriages = []
        navigation.close(restoreFocus: false)
        let next = WatchQuery(project: id?.project, actualAssignee: actualAssignee)
        if next == query { reloadList() }
        else { setQuery(next) }
    }

    func selectTab(_ value: WatchTab) {
        guard tab != value, selectedProject != nil else { return }
        tab = value
        navigation.close(restoreFocus: false)
        reloadList()
    }

    func setQuery(_ value: WatchQuery, debounce: Bool = false) {
        guard query != value else { return }
        query = value
        reloadList(debounce: debounce)
    }

    func toggle(_ triage: WatchID) {
        if expandedTriages.remove(triage) == nil { expandedTriages.insert(triage) }
    }

    func pageTickets(_ cursor: String?) {
        guard let cursor else { return }
        listCursor = cursor
        tickets = .loading
        run(listing: true)
    }

    func pageEpics(forward: Bool) {
        if forward, let epicNext { epicCursors.append(epicNext) }
        else if !forward, !epicCursors.isEmpty { epicCursors.removeLast() }
        else { return }
        epics = .loading
        run(listing: true)
    }

    func open(_ destination: WatchDestination, from source: WatchFocus? = nil) {
        guard !deniedProjects.contains(destination.id.project.opaqueID) else { return }
        navigation.open(destination, source: source ?? .row(destination))
        reloadDetail()
    }

    func back() { navigation.back(); reloadDetail() }

    func close() {
        navigation.close()
        reloadDetail()
    }

    func setPanel(_ panel: TicketPanel) {
        guard panel != navigation.current?.panel else { return }
        navigation.setPanel(panel)
        reloadDetail()
    }

    func setEpicArchived(_ value: Bool) {
        guard value != navigation.current?.archived else { return }
        navigation.setArchived(value)
        reloadDetail()
    }

    func pageDetail(forward: Bool) {
        if forward, let next = detail.value?.next { navigation.advance(next) }
        else if !forward, detailPreviousAvailable { navigation.previousPage() }
        else { return }
        run(detail: true)
    }

    func refresh() { run(projects: true, listing: true, detail: true) }

    private func reloadList(debounce: Bool = false) {
        listCursor = nil
        epicNext = nil
        epicCursors = []
        epicPreviousAvailable = false
        pageNotice = nil
        tickets = .loading
        epics = .loading
        run(listing: true, debounce: debounce)
    }

    private func reloadDetail() {
        detail = .loading
        run(detail: navigation.current != nil)
    }

    private func clearPages() {
        selection = UUID()
        action?.cancel()
        projects = .loading
        tickets = .loading
        epics = .loading
        detail = .loading
        listCursor = nil
        navigation.resetPages()
        epicCursors = []
        epicNext = nil
        epicPreviousAvailable = false
        pageNotice = nil
    }

    private func concealRevoked() {
        selection = UUID()
        action?.cancel()
        if let rows = projects.value {
            projects = .loaded(rows.filter { !deniedProjects.contains($0.id.project.opaqueID) })
        }
        if navigation.entries.contains(where: { deniedProjects.contains($0.destination.id.project.opaqueID) }) {
            navigation.close(restoreFocus: false)
            detail = .failed(.denied)
        }
        if let selectedProject, deniedProjects.contains(selectedProject.project.opaqueID) {
            self.selectedProject = nil
            tab = .tickets
            query = WatchQuery()
        }
        tickets = .loading
        epics = .loading
        listCursor = nil
    }

    private func run(projects: Bool = false, listing: Bool = false, detail: Bool = false, debounce: Bool = false) {
        selection = UUID()
        action?.cancel()
        let includeProjects = projects || self.projects.isLoading
        let includeListing = listing || (tab == .tickets ? tickets.isLoading : epics.isLoading)
        let includeDetail = detail || (navigation.current != nil && self.detail.isLoading)
        action = Task { [weak self] in
            do {
                if debounce { try await Task.sleep(for: .milliseconds(250)) }
                try await self?.load(projects: includeProjects, listing: includeListing, detail: includeDetail, generation: nil)
            } catch { return }
        }
    }

    private func load(projects readProjects: Bool, listing readListing: Bool, detail readDetail: Bool,
                      generation: ReconciliationGeneration?) async throws {
        guard let client, status != .revoked, status != .authenticationRequired else { return }
        let stamp = selection
        let query = self.query
        let entry = navigation.current
        let denied = deniedProjects
        let listingAllowed = query.project.opaqueID.map { !denied.contains($0) } ?? true
        let tab = self.tab
        let listCursor = self.listCursor
        let detailCursor = entry?.cursors.last
        let epicCursor = epicCursors.last
        let roster = projects.value ?? []
        func projectGeneration(_ scope: String?) -> String? {
            roster.first { $0.id.project.opaqueID == scope.opaqueID }?.value["grant_generation"].display
        }
        let scopeGeneration = projectGeneration(query.project)
        let detailGeneration = projectGeneration(entry?.destination.id.project)

        async let newProjects = capture(readProjects) {
            try await fetchProjects(client, denied: denied)
        }
        async let newTickets = capture(readListing && listingAllowed && tab == .tickets) {
            try await fetchTickets(client, query: query, cursor: listCursor, generation: scopeGeneration, denied: denied)
        }
        async let newEpics = capture(readListing && listingAllowed && tab == .epics) {
            guard let project = query.project else { throw ClientError.invalidRequest }
            return try await fetchEpics(client, project: project, cursor: epicCursor, generation: scopeGeneration)
        }
        async let newDetail = capture(readDetail && entry != nil) {
            guard let entry else { throw ClientError.invalidRequest }
            return try await WatchDetail.read(client, entry: entry, cursor: detailCursor, generation: detailGeneration)
        }
        let result = await (newProjects, newTickets, newEpics, newDetail)
        try Task.checkCancellation()
        guard stamp == selection, self.client === client, denied == deniedProjects else { return }

        func publish() {
            publishLoad(projects: result.0, tickets: result.1, epics: result.2, detail: result.3)
        }
        if let generation {
            try generation.publish(publish)
            // Keep the transport cursor at the last reconciled snapshot after a connection loss.
            if result.0?.isStale == true || result.1?.isStale == true || result.2?.isStale == true ||
                result.3?.isStale == true || result.3?.value?.issues.values.contains(.stale) == true {
                throw ClientError.offline
            }
        } else {
            publish()
        }
    }

    private func publishLoad(
        projects newProjects: WatchLoad<[WatchRow]>?,
        tickets newTickets: WatchLoad<(page: WatchTicketPage, reset: Bool)>?,
        epics newEpics: WatchLoad<(rows: [WatchRow], next: String?, reset: Bool)>?,
        detail newDetail: WatchLoad<WatchDetail>?
    ) {
        if let value = newProjects, !value.isStale || projects.value == nil { projects = value }
        if let value = newTickets, !value.isStale || tickets.value == nil {
            if value.value?.reset == true {
                self.listCursor = nil
                pageNotice = "The list changed. Showing its first page."
            }
            tickets = value.map { $0.page }
        }
        if let value = newEpics, !value.isStale || epics.value == nil {
            if value.value?.reset == true { epicCursors = [] }
            epicNext = value.value?.next
            epicPreviousAvailable = !epicCursors.isEmpty
            epics = value.map { $0.rows }
        }
        if let value = newDetail, !value.isStale || detail.value == nil {
            if value.value?.reset == true { navigation.resetCurrentPage() }
            detail = value
        }
    }
}

private func fetchProjects(_ client: ChecklistClient, denied: Set<OpaqueID>) async throws -> [WatchRow] {
    let result = try await client.watchRead(["v1", "projects"], [.init(name: "include_archived", value: "true")])
    guard case .array = result["projects"] else { throw ClientError.invalidResponse }
    return result["projects"].array.compactMap {
        WatchRow($0, project: $0["id"].string)
    }.filter { !denied.contains($0.id.project.opaqueID) }
}

private func capture<T: Sendable>(_ enabled: Bool, load: @Sendable () async throws -> T) async -> WatchLoad<T>? {
    guard enabled else { return nil }
    do { return .loaded(try await load()) }
    catch { return .failed(WatchIssue(error)) }
}

extension WatchLoad {
    func map<T>(_ transform: (Value) -> T) -> WatchLoad<T> {
        switch self {
        case .loading: .loading
        case .loaded(let value): .loaded(transform(value))
        case .failed(let issue): .failed(issue)
        }
    }
}

private func fetchTickets(_ client: ChecklistClient, query: WatchQuery, cursor: String?, generation: String?,
                          denied: Set<OpaqueID>) async throws -> (page: WatchTicketPage, reset: Bool) {
    func read(_ cursor: String?) async throws -> WatchTicketPage {
        let response = try await client.read(query.request(cursor: cursor, generation: generation))
        return try WatchTicketPage(response.decode(WatchValue.self), project: query.project, excluding: denied)
    }
    do { return (try await read(cursor), false) }
    catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil { return (try await read(nil), true) }
}
