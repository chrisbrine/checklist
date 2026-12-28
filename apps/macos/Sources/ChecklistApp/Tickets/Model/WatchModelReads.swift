import ChecklistOwner
import ChecklistTransport
import Foundation

extension WatchModel {
    func reloadList(debounce: Bool = false, clearFirst: Bool = false) {
        cancelContinuation()
        if tab == .epics { resetEpicPage(clear: clearFirst || epics.value == nil) }
        pageNotice = nil
        if tab == .tickets, clearFirst || tickets.value == nil { tickets = .loading }
        run(listing: true, debounce: debounce)
    }

    func reloadDetail(keepCurrent: Bool = false) {
        if !keepCurrent || detail.value == nil { detail = .loading }
        run(detail: navigation.current != nil)
    }

    private func isVisibleForDelta(_ id: WatchID) -> Bool {
        guard !deniedProjects.contains(id.project.opaqueID) else { return false }
        return query.project.map { $0.opaqueID == id.project.opaqueID } ?? true
    }

    func tryPatchTasks(
        _ ids: [WatchID], reloadDetail: Bool, generation: ReconciliationGeneration, client: ChecklistClient
    ) async throws -> Bool {
        guard !suppressListingReads, query.supportsDeltaPatch, let page = tickets.value else { return false }
        let relevant = ids.filter { isVisibleForDelta($0) }
        if relevant.isEmpty { return true }
        let stamp = selection
        guard let fetched = try await readDeltaTasks(relevant, client: client),
              let plan = planDelta(relevant, fetched: fetched.rows, on: page) else { return false }
        try Task.checkCancellation()
        guard stamp == selection, self.client === client else { return true }
        if !plan.updates.isEmpty || !plan.removals.isEmpty {
            let patched = page.applyingDelta(updated: plan.updates, removed: plan.removals, scoped: fetched.scoped)
            try generation.publish { tickets = .loaded(patched) }
        }
        if reloadDetail {
            try await load(projects: false, listing: false, detail: true, generation: generation)
        }
        return true
    }

    func run(projects: Bool = false, listing: Bool = false, detail: Bool = false, debounce: Bool = false) {
        selection = UUID()
        action?.cancel()
        let includeProjects = projects || self.projects.isLoading
        let includeListing = listing || (tab == .tickets ? tickets.isLoading : epics.isLoading)
        let includeDetail = detail || (navigation.current != nil && self.detail.isLoading)
        let refresh = beginTicketRefresh(includeListing)
        action = Task { [weak self] in
            defer { self?.endTicketRefresh(refresh) }
            do {
                if debounce { try await Task.sleep(for: .milliseconds(250)) }
                try await self?.load(projects: includeProjects, listing: includeListing, detail: includeDetail, generation: nil)
            } catch { return }
        }
    }

    func load(projects: Bool, listing: Bool, detail: Bool, generation: ReconciliationGeneration?) async throws {
        try await WatchWindowReads.$windowID.withValue(windowID) {
            try await loadWindow(projects: projects, listing: listing, detail: detail, generation: generation)
        }
    }

    private func loadWindow(projects readProjects: Bool, listing readListing: Bool, detail readDetail: Bool,
                            generation: ReconciliationGeneration?) async throws {
        guard let client, canLoadWindow(generation: generation) else { return }
        let stamp = selection
        let query = self.query
        let entry = nativeDetailEntry
        let denied = deniedProjects
        let listingAllowed = canLoadListing(project: query.project, denied: denied)
        let tab = self.tab
        let detailCursor = entry?.cursors.last
        let epicFilter = epicCatalog
        let epicCursor = epicCursors.last
        let scopeGeneration = projectGeneration(query.project)
        let detailGeneration = projectGeneration(entry?.destination.id.project)
        let keepPages = ticketReloadPageCount(generation: generation)

        async let newProjects = capture(readProjects) {
            try await fetchProjects(client, denied: denied)
        }
        let ticketScope = TicketFetchScope(generation: scopeGeneration, denied: denied, includeSources: supportsSourcesFacet)
        async let newTickets = capture(readListing && listingAllowed && tab == .tickets) {
            try await fetchTicketPages(client, query: query, pages: keepPages, scope: ticketScope)
        }
        async let newEpics = capture(readListing && listingAllowed && tab == .epics) {
            guard let project = query.project else { throw ClientError.invalidRequest }
            return try await EpicCatalogPage.read(client, project: project, filter: epicFilter,
                                                  cursor: epicCursor, generation: scopeGeneration)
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

    private func canLoadWindow(generation: ReconciliationGeneration?) -> Bool {
        // Reconnect after a 401 SSE refusal reconciles while status is still .authenticationRequired.
        status != .revoked && (generation != nil || status != .authenticationRequired)
    }

    private func canLoadListing(project: String?, denied: Set<OpaqueID>) -> Bool {
        !suppressListingReads && (project.opaqueID.map { !denied.contains($0) } ?? true)
    }

    private func publishLoad(
        projects newProjects: WatchLoad<[WatchRow]>?,
        tickets newTickets: WatchLoad<WatchTicketPage>?,
        epics newEpics: WatchLoad<EpicCatalogPage>?,
        detail newDetail: WatchLoad<WatchDetail>?
    ) {
        if let value = newProjects, !value.isStale || projects.value == nil { projects = value }
        if let value = newTickets { publishTicketRead(value) }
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

extension WatchModel {
    func prepareReconciliation(_ client: ChecklistClient, bootstrap: Bool,
                                       revoked: Set<OpaqueID>, grantChanged: Bool) {
        if self.client !== client { detachLocal(); self.client = client; deniedProjects = [] }
        if bootstrap {
            deniedProjects = []
            cancelContinuation()
            if projects.value == nil && tickets.value == nil { clearPages() }
        }
        if !revoked.isEmpty {
            deniedProjects.formUnion(revoked)
            concealRevoked()
        }
        if grantChanged {
            selection = UUID()
            action?.cancel()
            cancelContinuation()
            if tickets.value == nil { tickets = .loading }
            resetEpicPage(clear: epics.value == nil)
        }
        available = true
    }

    func clearPages() {
        selection = UUID()
        action?.cancel()
        cancelContinuation()
        ticketRefreshes.removeAll()
        projects = .loading
        tickets = .loading
        detail = .loading
        navigation.resetPages()
        resetEpicPage(clear: true)
        pageNotice = nil
    }

    private func resetEpicPage(clear: Bool = true) {
        if clear { epics = .loading }
        epicCursors = []
        epicNext = nil
        epicPreviousAvailable = false
    }

    private func concealRevoked() {
        selection = UUID()
        action?.cancel()
        cancelContinuation()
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
            epicCatalog.text = ""
        }
        tickets = .loading
        resetEpicPage()
    }
}

extension WatchModel {
    func beginTicketRefresh(_ listing: Bool) -> UUID? {
        guard listing, !suppressListingReads, tab == .tickets else { return nil }
        cancelContinuation()
        let id = UUID()
        ticketRefreshes.insert(id)
        return id
    }

    func endTicketRefresh(_ id: UUID?) {
        if let id { ticketRefreshes.remove(id) }
    }

    private func publishTicketRead(_ value: WatchLoad<WatchTicketPage>) {
        if value.isStale, let page = tickets.value {
            if page.next != nil { continuationIssue = .stale }
            return
        }
        cancelContinuation()
        pageNotice = nil
        if case .loaded(let fresh) = value {
            let becameSupported = !supportsSourcesFacet && fresh.sourcesFacet != nil
            if fresh.sourcesFacet != nil { supportsSourcesFacet = true }
            if let existing = tickets.value {
                tickets = .loaded(fresh.preservingIdentity(from: existing))
            } else {
                tickets = value
            }
            if becameSupported && (query.sourceProvider != nil || query.externalState != nil) {
                run(listing: true)
            }
        } else {
            tickets = value
        }
    }

    package func loadNextTicketPage(_ cursor: String, in pageID: UUID, retry: Bool = false) {
        guard !isRefreshingTickets, let client, tab == .tickets, let page = tickets.value, page.readID == pageID,
              page.next.opaqueID == cursor.opaqueID, continuation == nil,
              (continuationIssue == nil || retry) else { return }
        let query = self.query, generation = projectGeneration(query.project)
        let scope = TicketFetchScope(generation: generation, denied: deniedProjects, includeSources: supportsSourcesFacet)
        continuationIssue = nil
        let windowID = self.windowID
        continuation = Task { [weak self] in
            let result = await WatchWindowReads.$windowID.withValue(windowID) {
                await capture(true) { try await fetchTickets(client, query: query, cursor: cursor, scope: scope) }
            }
            guard !Task.isCancelled, let self else { return }
            continuation = nil
            guard tickets.value?.readID == pageID,
                  projectGeneration(query.project).opaqueID == generation.opaqueID else { return }
            publishContinuation(result, after: page, cursor: cursor)
        }
    }

    private func publishContinuation(_ result: WatchLoad<(page: WatchTicketPage, reset: Bool)>?,
                                     after loaded: WatchTicketPage, cursor: String) {
        switch result {
        case .loaded(let updated):
            let repeatedCursor = updated.page.next.opaqueID == cursor.opaqueID
            if updated.reset {
                tickets = .loaded(updated.page)
                pageNotice = "The list changed. Showing its first page."
            } else if !repeatedCursor {
                tickets = .loaded(loaded.appending(updated.page))
            }
            if repeatedCursor { continuationIssue = .failed }
        case .failed(let issue):
            continuationIssue = issue
        default: break
        }
    }

    private func cancelContinuation() {
        continuation?.cancel()
        continuation = nil
        continuationIssue = nil
    }

    private func ticketReloadPageCount(generation: ReconciliationGeneration?) -> Int {
        guard generation != nil, tab == .tickets else { return 1 }
        return max(1, tickets.value?.loadedPages ?? 1)
    }

    func projectGeneration(_ scope: String?) -> String? {
        projects.value?.first { $0.id.project.opaqueID == scope.opaqueID }?.value["grant_generation"].display
    }
}

private func capture<T: Sendable>(_ enabled: Bool, load: @Sendable () async throws -> T) async -> WatchLoad<T>? {
    guard enabled else { return nil }
    do { return .loaded(try await load()) }
    catch { return .failed(WatchIssue(error)) }
}
