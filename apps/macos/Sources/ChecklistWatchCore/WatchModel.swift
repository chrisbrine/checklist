import ChecklistIntegrationModels
import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

@MainActor @Observable
package final class WatchModel {
    package internal(set) var projects: WatchLoad<[WatchRow]> = .loading
    package internal(set) var navigation = WatchNavigation()
    package internal(set) var status: StreamStatus = .resynchronizing
    package internal(set) var selectedProject: WatchID?
    package internal(set) var tab = WatchTab.tickets
    package internal(set) var query = WatchQuery()
    package internal(set) var expandedTriages: Set<WatchID> = []
    package internal(set) var available = false
    package internal(set) var invalidationID = UUID()
    package private(set) var admissionInvalidationID = UUID()
    package private(set) var storageInvalidationID = UUID()
    package private(set) var integrationInvalidationID = UUID()
    package internal(set) var integrationsAvailable: Bool?
    package internal(set) var integrationProviders: [String: IntegrationProviderManifest] = [:]
    /// Changes when the media types or waiting takes of the selected project may have changed.
    package private(set) var mediaInvalidationID = UUID()
    package internal(set) var iconScopeRevision = 0
    package internal(set) var epicSearch = ""
    package internal(set) var includesArchivedEpics = false

    @ObservationIgnored package internal(set) var client: ChecklistClient?
    @ObservationIgnored var action: Task<Void, Never>?
    @ObservationIgnored var selection = UUID()
    @ObservationIgnored var deniedProjects: Set<OpaqueID> = []
    @ObservationIgnored weak var workspacePeers: WatchWorkspacePeers?
    /// The last media read failed, so the next change of any kind repeats it.
    @ObservationIgnored package var needsMedia = false
    @ObservationIgnored private var mediaChange: Task<Void, Never>?
    @ObservationIgnored private var mediaLimit: ContinuousClock.Instant?
    @ObservationIgnored private var lastMediaChange = ContinuousClock.now
    @ObservationIgnored var providerRead: Task<Void, Never>?
    let windowID: UUID?

    package init(windowID: UUID? = nil) { self.windowID = windowID }

    package var project: WatchRow? { projects.value?.first { $0.id == selectedProject } }
    package var canRefresh: Bool { client != nil && (status == .current || status == .stale) }

    package func reconcile(_ bootstrap: WorkspaceBootstrap?, changes: [ResourceInvalidation],
                           generation: ReconciliationGeneration, client: ChecklistClient) async throws {
        let events = WatchInvalidations(bootstrap, changes)
        let watchers = [self] + (workspacePeers?.liveWatchers ?? [])
        try generation.publish {
            for watcher in watchers { watcher.prepare(events, client: client) }
        }
        try workspacePeers?.prepareAuxiliary?(events.bootstrap, changes, generation)
        for watcher in watchers {
            try await watcher.readPrepared(events, generation: generation, client: client)
        }
        try await workspacePeers?.reconcileAuxiliary?(bootstrap, changes, generation, client)
    }

    private func prepare(_ events: WatchInvalidations, client: ChecklistClient) {
        prepareReconciliation(client, bootstrap: events.bootstrap, revoked: events.revoked,
                              grantChanged: events.grantChanged)
        if events.changed { invalidationID = UUID() }
        if events.admissionChanged { admissionInvalidationID = UUID() }
        if events.affectsMedia(of: selectedProject) || (needsMedia && events.changed) {
            // Media is not read before the connection is current, and a new grant starts its own read.
            if status == .current, !events.scopeChanged { joinMediaChange() } else { changeMedia() }
        }
        if events.storageChanged { storageInvalidationID = UUID() }
        applyIntegrationEvents(events, client: client)
        if events.scopeChanged { iconScopeRevision += 1 }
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

    private func readPrepared(_ events: WatchInvalidations, generation: ReconciliationGeneration,
                              client: ChecklistClient) async throws {
        guard events.refreshProjects else { return }
        // Revalidate after a foreground read to apply the later snapshot.
        await action?.value
        try Task.checkCancellation()
        guard self.client === client else { return }
        try await load(projects: true, generation: generation)
    }

    func joinWorkspace(from primary: WatchModel) {
        detachLocal()
        applyConnectionStatus(primary.status)
        guard let client = primary.client, primary.available else { return }
        self.client = client
        deniedProjects = primary.deniedProjects
        iconScopeRevision = primary.iconScopeRevision
        integrationsAvailable = primary.integrationsAvailable
        integrationProviders = primary.integrationProviders
        projects = primary.projects
        available = true
        if projects.isLoading { run(projects: true) }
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
            epicSearch = ""
            includesArchivedEpics = false
            navigation.close(restoreFocus: false)
            projects = .failed(.denied)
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
        integrationsAvailable = nil
        integrationProviders = [:]
        status = .resynchronizing
        selectedProject = nil
        tab = .tickets
        query = WatchQuery()
        epicSearch = ""
        includesArchivedEpics = false
        expandedTriages = []
        navigation.close(restoreFocus: false)
        clearPages()
    }

    package func selectProject(_ id: WatchID?, actualAssignee: String? = nil) {
        guard selectedProject != id || tab != .tickets || actualAssignee != nil else { return }
        if selectedProject != id { epicSearch = "" }
        selectedProject = id
        tab = .tickets
        expandedTriages = []
        navigation.close(restoreFocus: false)
        var next = WatchQuery(project: id?.project, actualAssignee: actualAssignee)
        next.applyDisplayDefaults(project?.value)
        query = next
    }

    package func selectTab(_ value: WatchTab) {
        guard tab != value, selectedProject != nil else { return }
        tab = value
        navigation.close(restoreFocus: false)
    }

    package func setQuery(_ value: WatchQuery) {
        guard query != value else { return }
        query = value
    }

    package func toggle(_ triage: WatchID) {
        if expandedTriages.remove(triage) == nil { expandedTriages.insert(triage) }
    }

    package func setEpicSearch(_ value: String) {
        guard epicSearch != value else { return }
        epicSearch = value
    }

    package func setIncludesArchivedEpics(_ value: Bool) {
        guard includesArchivedEpics != value else { return }
        includesArchivedEpics = value
    }
}

extension WatchModel {
    package func open(_ destination: WatchDestination, from source: WatchFocus? = nil) {
        guard !deniedProjects.contains(destination.id.project.opaqueID) else { return }
        navigation.open(destination, source: source ?? .row(destination))
    }

    package func back() { navigation.back() }
    package func close() { navigation.close() }

    package func setPanel(_ panel: TicketPanel) {
        guard panel != navigation.current?.panel else { return }
        navigation.setPanel(panel)
    }

    package func refresh() {
        invalidationID = UUID()
        admissionInvalidationID = UUID()
        changeMedia()
        run(projects: true)
    }

    func applyIntegrationEvents(_ events: WatchInvalidations, client: ChecklistClient) {
        if events.integrationChanged { integrationInvalidationID = UUID() }
        if events.bootstrap || integrationsAvailable == nil { scheduleIntegrationProvidersLoad(client: client) }
    }
}
