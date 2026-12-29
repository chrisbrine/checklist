import ChecklistIntegrations
import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

@MainActor @Observable
package final class WatchModel {
    package internal(set) var projects: WatchLoad<[WatchRow]> = .loading
    package internal(set) var tickets: WatchLoad<WatchTicketPage> = .loading
    package internal(set) var epics: WatchLoad<[WatchRow]> = .loading
    package internal(set) var detail: WatchLoad<WatchDetail> = .loading
    package internal(set) var navigation = WatchNavigation()
    package internal(set) var status: StreamStatus = .resynchronizing
    package internal(set) var selectedProject: WatchID?
    package internal(set) var tab = WatchTab.tickets
    package internal(set) var query = WatchQuery()
    package internal(set) var expandedTriages: Set<WatchID> = []
    package internal(set) var available = false
    package internal(set) var pageNotice: String?
    package internal(set) var continuationIssue: WatchIssue?
    package internal(set) var invalidationID = UUID()
    package private(set) var admissionInvalidationID = UUID()
    package private(set) var storageInvalidationID = UUID()
    package private(set) var integrationInvalidationID = UUID()
    package internal(set) var supportsSourcesFacet = false
    package internal(set) var integrationsAvailable: Bool?
    package internal(set) var integrationProviders: [String: IntegrationProviderManifest] = [:]
    /// Changes when the media types or waiting takes of the selected project may have changed.
    package private(set) var mediaInvalidationID = UUID()
    package internal(set) var iconScopeRevision = 0
    var ticketRefreshes: Set<UUID> = []
    package internal(set) var epicNext: String?
    package internal(set) var epicPreviousAvailable = false
    var epicCatalog = EpicCatalogFilter()

    @ObservationIgnored package internal(set) var client: ChecklistClient?
    @ObservationIgnored var action: Task<Void, Never>?
    @ObservationIgnored var continuation: Task<Void, Never>?
    @ObservationIgnored var selection = UUID()
    @ObservationIgnored var epicCursors: [String] = []
    @ObservationIgnored var deniedProjects: Set<OpaqueID> = []
    @ObservationIgnored weak var workspacePeers: WatchWorkspacePeers?
    /// The last media read failed, so the next change of any kind repeats it.
    @ObservationIgnored package var needsMedia = false
    /// Workspace pages read their own lists and records. Native evidence still uses this model.
    @ObservationIgnored package var suppressListingReads = false
    @ObservationIgnored private var mediaChange: Task<Void, Never>?
    @ObservationIgnored private var mediaLimit: ContinuousClock.Instant?
    @ObservationIgnored private var lastMediaChange = ContinuousClock.now
    @ObservationIgnored var providerRead: Task<Void, Never>?
    let windowID: UUID?

    package init(windowID: UUID? = nil) { self.windowID = windowID }

    var nativeDetailEntry: WatchNavigation.Entry? {
        let entry = navigation.current
        if case .evidence = entry?.destination { return entry }
        return suppressListingReads ? nil : entry
    }

    package var detailPreviousAvailable: Bool { navigation.current?.cursors.isEmpty == false }
    package var project: WatchRow? { projects.value?.first { $0.id == selectedProject } }
    package var canRefresh: Bool { client != nil && (status == .current || status == .stale) }
    package var isRefreshingTickets: Bool { !ticketRefreshes.isEmpty }
    package var epicSearch: String { epicCatalog.text }
    package var includesArchivedEpics: Bool { epicCatalog.includesArchived }

    package func reconcile(_ bootstrap: WorkspaceBootstrap?, changes: [ResourceInvalidation],
                           generation: ReconciliationGeneration, client: ChecklistClient) async throws {
        let events = WatchInvalidations(bootstrap, changes)
        let watchers = [self] + (workspacePeers?.liveWatchers ?? [])
        var work: [WatchReconciliation] = []
        try generation.publish {
            work = watchers.map { $0.prepare(events, client: client) }
        }
        defer { work.forEach { $0.watcher.endTicketRefresh($0.refresh) } }
        try workspacePeers?.prepareAuxiliary?(events.bootstrap, changes, generation)
        for step in work {
            try await step.watcher.readPrepared(
                events, changes: changes, listing: step.listing, generation: generation, client: client
            )
        }
        try await workspacePeers?.reconcileAuxiliary?(bootstrap, changes, generation, client)
    }

    private func prepare(_ events: WatchInvalidations, client: ChecklistClient) -> WatchReconciliation {
        let listing = events.reloadListing(project: selectedProject)
        prepareReconciliation(client, bootstrap: events.bootstrap, revoked: events.revoked,
                              grantChanged: listing && events.grantChanged)
        if events.changed { invalidationID = UUID() }
        if events.admissionChanged { admissionInvalidationID = UUID() }
        if events.affectsMedia(of: selectedProject) || (needsMedia && events.changed) {
            // Media is not read before the connection is current, and a new grant starts its own read.
            if status == .current, !events.scopeChanged { joinMediaChange() } else { changeMedia() }
        }
        if events.storageChanged { storageInvalidationID = UUID() }
        applyIntegrationEvents(events, client: client)
        if events.scopeChanged { iconScopeRevision += 1 }
        return WatchReconciliation(watcher: self, listing: listing, refresh: beginTicketRefresh(listing))
    }

    /// Joins changes that are less than half a second apart. Steady changes count every two seconds, so each read can end.
    package func joinMediaChange() {
        mediaChange?.cancel()
        let now = ContinuousClock.now, limit = mediaLimit ?? now + .seconds(2)
        mediaLimit = limit
        let due = max(min(now + .milliseconds(500), limit), lastMediaChange + .seconds(2))
        mediaChange = Task { [weak self] in
            guard (try? await Task.sleep(until: due, clock: .continuous)) != nil else { return }
            self?.changeMedia()
        }
    }

    private func changeMedia() {
        mediaChange?.cancel()
        mediaChange = nil
        mediaLimit = nil
        lastMediaChange = .now
        mediaInvalidationID = UUID()
    }

    private func readPrepared(_ events: WatchInvalidations, changes: [ResourceInvalidation], listing: Bool,
                              generation: ReconciliationGeneration, client: ChecklistClient) async throws {
        let detailAffected = nativeDetailEntry.map {
            events.affectsDetail($0, detailIsLoading: detail.isLoading)
        } ?? false
        guard listing || detailAffected || events.refreshProjects else { return }
        // Revalidate after a foreground read to apply the later snapshot.
        await action?.value
        try Task.checkCancellation()
        guard self.client === client else { return }
        if !events.refreshProjects, listing, tab == .tickets,
           let patchIDs = Self.taskPatchIDs(changes, events: events),
           try await tryPatchTasks(patchIDs, reloadDetail: detailAffected, generation: generation, client: client) {
            return
        }
        try await load(projects: events.refreshProjects, listing: listing,
                       detail: events.global || detailAffected, generation: generation)
    }

    private static func taskPatchIDs(_ changes: [ResourceInvalidation], events: WatchInvalidations) -> [WatchID]? {
        guard !events.global, events.revoked.isEmpty, !events.grantChanged, !changes.isEmpty else { return nil }
        var seen = Set<WatchID>()
        var ids: [WatchID] = []
        for change in changes {
            guard ["task", "ticket"].contains(change.entityKind ?? ""),
                  let project = change.projectID, let entity = change.entityID else { return nil }
            let id = WatchID(project, entity)
            if seen.insert(id).inserted { ids.append(id) }
            if ids.count > 50 { return nil }
        }
        return ids.isEmpty ? nil : ids
    }

    func joinWorkspace(from primary: WatchModel) {
        detachLocal()
        applyConnectionStatus(primary.status)
        guard let client = primary.client, primary.available else { return }
        self.client = client
        deniedProjects = primary.deniedProjects
        iconScopeRevision = primary.iconScopeRevision
        supportsSourcesFacet = primary.supportsSourcesFacet
        integrationsAvailable = primary.integrationsAvailable
        integrationProviders = primary.integrationProviders
        projects = primary.projects
        available = true
        run(listing: true)
    }

    package func connectionStatus(_ status: StreamStatus?) {
        applyConnectionStatus(status)
        workspacePeers?.liveWatchers.forEach { $0.applyConnectionStatus(status) }
    }

    private func applyConnectionStatus(_ status: StreamStatus?) {
        guard let status else { detachLocal(); return }
        self.status = status
        if status == .revoked || status == .authenticationRequired {
            clearPages()
            selectedProject = nil
            tab = .tickets
            query = WatchQuery()
            epicCatalog = EpicCatalogFilter()
            navigation.close(restoreFocus: false)
            projects = .failed(.denied)
            tickets = .failed(.denied)
            available = false
        }
    }

    package func detach() {
        detachLocal()
        workspacePeers?.liveWatchers.forEach { $0.detachLocal() }
    }

    func detachLocal() {
        providerRead?.cancel(); providerRead = nil
        client = nil
        available = false
        supportsSourcesFacet = false
        integrationsAvailable = nil
        integrationProviders = [:]
        status = .resynchronizing
        selectedProject = nil
        tab = .tickets
        query = WatchQuery()
        epicCatalog = EpicCatalogFilter()
        expandedTriages = []
        navigation.close(restoreFocus: false)
        clearPages()
    }

    package func selectProject(_ id: WatchID?, actualAssignee: String? = nil) {
        guard selectedProject != id || tab != .tickets || actualAssignee != nil else { return }
        let projectChanged = selectedProject != id
        if projectChanged { epicCatalog.text = "" }
        selectedProject = id
        tab = .tickets
        expandedTriages = []
        navigation.close(restoreFocus: false)
        var next = WatchQuery(project: id?.project, actualAssignee: actualAssignee)
        next.applyDisplayDefaults(project?.value)
        if next == query { reloadList(clearFirst: projectChanged) }
        else { setQuery(next, clearFirst: projectChanged) }
    }

    package func selectTab(_ value: WatchTab) {
        guard tab != value, selectedProject != nil else { return }
        tab = value
        navigation.close(restoreFocus: false)
        reloadList(clearFirst: value == .epics && epics.value == nil)
    }

    package func setQuery(_ value: WatchQuery, debounce: Bool = false, clearFirst: Bool = false) {
        guard query != value else { return }
        query = value
        reloadList(debounce: debounce, clearFirst: clearFirst)
    }

    package func toggle(_ triage: WatchID) {
        if expandedTriages.remove(triage) == nil { expandedTriages.insert(triage) }
    }

    package func pageEpics(forward: Bool) {
        guard tab == .epics, epics.value != nil else { return }
        if forward, let epicNext { epicCursors.append(epicNext) }
        else if !forward, !epicCursors.isEmpty { epicCursors.removeLast() }
        else { return }
        epics = .loading
        run(listing: true)
    }

    package func setEpicSearch(_ value: String) {
        guard epicCatalog.text != value else { return }
        epicCatalog.text = value
        reloadList(debounce: !value.isEmpty, clearFirst: true)
    }

    package func setIncludesArchivedEpics(_ value: Bool) {
        guard epicCatalog.includesArchived != value else { return }
        epicCatalog.includesArchived = value
        reloadList(clearFirst: true)
    }
}

extension WatchModel {
    package func open(_ destination: WatchDestination, from source: WatchFocus? = nil) {
        guard !deniedProjects.contains(destination.id.project.opaqueID) else { return }
        navigation.open(destination, source: source ?? .row(destination))
        reloadDetail()
    }

    package func back() { navigation.back(); reloadDetail() }

    package func close() {
        navigation.close()
        reloadDetail()
    }

    package func setPanel(_ panel: TicketPanel) {
        guard panel != navigation.current?.panel else { return }
        navigation.setPanel(panel)
        reloadDetail(keepCurrent: true)
    }

    package func setEpicArchived(_ value: Bool) {
        guard value != navigation.current?.archived else { return }
        navigation.setArchived(value)
        reloadDetail(keepCurrent: true)
    }

    package func pageDetail(forward: Bool) {
        if forward, let next = detail.value?.next { navigation.advance(next) }
        else if !forward, detailPreviousAvailable { navigation.previousPage() }
        else { return }
        run(detail: true)
    }

    package func refresh() { invalidationID = UUID(); admissionInvalidationID = UUID(); changeMedia(); run(projects: true, listing: true, detail: true) }
}

extension WatchModel {
    func applyIntegrationEvents(_ events: WatchInvalidations, client: ChecklistClient) {
        if events.integrationChanged { integrationInvalidationID = UUID() }
        if events.bootstrap || integrationsAvailable == nil { scheduleIntegrationProvidersLoad(client: client) }
    }
}
