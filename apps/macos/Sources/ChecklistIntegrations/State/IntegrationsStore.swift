import Foundation
import Observation

public enum IntegrationsSectionKey: String, Hashable, Sendable { case providers, overview, status }

public struct LinkedProjectGroup: Identifiable, Equatable, Sendable {
    public var id: String { project.id }
    public let project: IntegrationProjectSummary, links: [IntegrationLink]
}

/// Main `@MainActor` observable store driving Settings → Integrations (§2, §6.3, §B #7-#13).
@MainActor
@Observable
public final class IntegrationsStore {
    public static let projectPickerThreshold = 6, minIntervalHours = 24, maxIntervalHours = 720

    public internal(set) var providers: [IntegrationProviderManifest] = []; public internal(set) var connections: [IntegrationConnection] = []
    public internal(set) var links: [IntegrationLink] = []; public internal(set) var status = IntegrationStatusSnapshot()
    public var projects: [IntegrationProjectSummary]
    /// Project settings keep all link identities for duplicate detection but only load details for this project.
    package var detailProjectID: String?

    public internal(set) var loading = false; public internal(set) var hasLoaded = false; public internal(set) var hasSuccessfulOverview = false
    public internal(set) var isStale = false; public internal(set) var accessRefused = false; public internal(set) var featureUnavailable = false
    public internal(set) var sectionErrors: [IntegrationsSectionKey: String] = [:]
    public internal(set) var actionError: String?; public internal(set) var intervalError: String?
    public internal(set) var uncertainCommandID: String?; public internal(set) var uncertainMessage: String?
    public internal(set) var validatingConnectionIDs: Set<String> = []
    public internal(set) var savingInterval = false; public internal(set) var resumingLinks = false; public internal(set) var startingCheckScope: String?
    public internal(set) var activeProjectRuns: [String: IntegrationCheckRun] = [:]
    public internal(set) var lastAnnouncement: String?

    public var showingCustomInterval = false; public var customIntervalText = ""; public var selectedProjectFilterID: String?
    public var timeZone: TimeZone = .autoupdatingCurrent

    @ObservationIgnored let client: any IntegrationsClientProtocol; @ObservationIgnored let announce: @MainActor (String) -> Void
    @ObservationIgnored let loadProjectEpics: (@Sendable (String) async -> [IntegrationEpicSummary])?
    @ObservationIgnored public var loadProjectGitRemotes: (@Sendable (String) async -> [String])?
    @ObservationIgnored var loadedEpicProjectIDs: Set<String> = []; @ObservationIgnored var trackedCheckProjectIDs: Set<String> = []
    @ObservationIgnored var wasCheckActive = false

    public init(
        client: any IntegrationsClientProtocol, projects: [IntegrationProjectSummary] = [],
        timeZone: TimeZone = .autoupdatingCurrent,
        loadProjectEpics: (@Sendable (String) async -> [IntegrationEpicSummary])? = nil,
        announce: @escaping @MainActor (String) -> Void = { IntegrationVoiceOver.announce($0) }
    ) {
        self.client = client; self.projects = projects; self.timeZone = timeZone
        self.loadProjectEpics = loadProjectEpics; self.announce = announce
    }

    public var enabledProviders: [IntegrationProviderManifest] { providers.filter(\.enabled) }
    public var activeConnections: [IntegrationConnection] { connections.filter { $0.state == .active } }

    public func linkCount(for connectionID: String) -> Int {
        let counted = links.filter { $0.connectionID == connectionID }.count
        if let serverCount = connection(for: connectionID)?.serverLinkCount { return max(counted, serverCount) }
        return counted
    }

    public var visibleConnections: [IntegrationConnection] { connections.filter { $0.state != .revoked || linkCount(for: $0.id) > 0 } }
    public var isEmptyState: Bool { hasSuccessfulOverview && visibleConnections.isEmpty && links.isEmpty && sectionErrors.isEmpty && !isStale }
    public var isOfflineFirstLoad: Bool { hasLoaded && !hasSuccessfulOverview && isStale }
    public var hasPausedLinks: Bool { status.pausedRestoreCount > 0 || links.contains { $0.state == .pausedRestore } }
    public var usesProjectPicker: Bool { linkedProjectGroups.count > Self.projectPickerThreshold }

    public var linkedProjectGroups: [LinkedProjectGroup] {
        let grouped = Dictionary(grouping: links, by: \.projectID)
        let projectMap = Dictionary(uniqueKeysWithValues: projects.map { ($0.id, $0) })
        return grouped.map { projectID, projectLinks in
            let summary = projectMap[projectID] ?? IntegrationProjectSummary(id: projectID, name: "Project")
            let sorted = projectLinks.sorted { $0.scopeDisplay.localizedCaseInsensitiveCompare($1.scopeDisplay) == .orderedAscending }
            return LinkedProjectGroup(project: summary, links: sorted)
        }
        .sorted { $0.project.name.localizedCaseInsensitiveCompare($1.project.name) == .orderedAscending }
    }

    public var displayedProjectGroups: [LinkedProjectGroup] {
        let all = linkedProjectGroups
        guard usesProjectPicker else { return all }
        let chosenID = selectedProjectFilterID ?? all.first?.id
        return all.filter { $0.id == chosenID }
    }

    public func provider(for id: String) -> IntegrationProviderManifest? { providers.first { $0.id == id } }
    public func connection(for id: String) -> IntegrationConnection? { connections.first { $0.id == id } }
    public func isAccountFailed(connectionID: String) -> Bool { connection(for: connectionID)?.state != .active }
    public func isProjectCoveredByActiveCheck(_ projectID: String) -> Bool {
        (status.activeRun?.covers(projectID: projectID) ?? false) || (activeProjectRuns[projectID]?.state.isActive == true)
    }

    public var displayedActiveRuns: [IntegrationCheckRun] {
        if let global = status.activeRun, global.state.isActive { return [global] }
        return activeProjectRuns.keys.sorted().compactMap { pid in
            guard let run = activeProjectRuns[pid], run.state.isActive else { return nil }
            return run
        }
    }

    public func recordStartedProjectCheck(projectID: String, runID: String) {
        trackedCheckProjectIDs.insert(projectID)
        var pending = IntegrationCheckRun(id: runID, state: .running)
        pending.scopeKind = .project; pending.projectID = projectID
        activeProjectRuns[projectID] = pending
    }

    public func epicDisplayName(for link: IntegrationLink) -> String? {
        if let name = link.epicName, !name.isEmpty { return name }
        guard let epicID = link.epicID else { return nil }
        return projects.first(where: { $0.id == link.projectID })?.epics.first(where: { $0.id == epicID })?.name
    }

    public func methodDisplayLabel(for connection: IntegrationConnection) -> String {
        provider(for: connection.providerID)?.methodLabel(for: connection.setupMethod) ?? connection.methodLabel
    }

    public func refresh(eventProjectID: String? = nil) async {
        let isFirstLoad = !hasLoaded
        if isFirstLoad { loading = true }
        defer { if isFirstLoad { loading = false } }

        async let pRes = captureResult { try await self.client.fetchProviders() }
        async let oRes = captureResult { try await self.client.fetchOverview() }
        async let sRes = captureResult { try await self.client.fetchStatus() }
        let (providersOut, overviewOut, statusOut) = await (pRes, oRes, sRes)
        guard !Task.isCancelled else { return }

        let allResults: [(IntegrationsSectionKey, Error?)] = [
            (.providers, providersOut.failureError), (.overview, overviewOut.failureError), (.status, statusOut.failureError),
        ]
        if allResults.contains(where: { ($0.1 as? IntegrationsClientError)?.isAccessRefused == true }) {
            clearOnAccessRefused(); hasLoaded = true; return
        }
        applyBatchFlags(allResults)
        applySuccesses(providers: providersOut, overview: overviewOut, status: statusOut)
        await refreshProjectStatuses(extraProjectIDs: eventProjectID.map { [$0] } ?? [])
        hasLoaded = true; reconcileSelectedProject(); announceCheckTransition()
        await loadMissingLinkedProjectEpics()
    }

    private func refreshProjectStatuses(extraProjectIDs: Set<String> = []) async {
        let projectIDs = Set(links.map(\.projectID))
            .union(trackedCheckProjectIDs)
            .union(Set(activeProjectRuns.keys))
            .union(extraProjectIDs)
        guard !projectIDs.isEmpty else { return }
        for pid in projectIDs.sorted() {
            if let detailProjectID, pid != detailProjectID { continue }
            guard let snap = try? await client.fetchStatus(projectID: pid), !Task.isCancelled else { continue }
            if let run = snap.activeRun, run.scopeKind == .project, run.state.isActive {
                activeProjectRuns[pid] = run
            } else {
                activeProjectRuns.removeValue(forKey: pid); trackedCheckProjectIDs.remove(pid)
            }
        }
    }

    private func loadMissingLinkedProjectEpics() async {
        guard let loader = loadProjectEpics else { return }
        let needed = Set(links.compactMap { link -> String? in
            guard let epicID = link.epicID, !epicID.isEmpty, (link.epicName ?? "").isEmpty else { return nil }
            let hasLocal = projects.first(where: { $0.id == link.projectID })?.epics.contains(where: { $0.id == epicID }) == true
            return hasLocal || loadedEpicProjectIDs.contains(link.projectID) ? nil : link.projectID
        })
        for projectID in needed.sorted() {
            if let detailProjectID, projectID != detailProjectID { continue }
            let epics = await loader(projectID)
            guard !Task.isCancelled else { return }
            loadedEpicProjectIDs.insert(projectID)
            if let idx = projects.firstIndex(where: { $0.id == projectID }) { projects[idx].epics = epics }
        }
    }

    private func applyBatchFlags(_ results: [(IntegrationsSectionKey, Error?)]) {
        let nonCancelled = results.filter { !isCancellation($0.1) }
        let wireErrors = nonCancelled.compactMap { $0.1 as? IntegrationsClientError }
        accessRefused = false; isStale = wireErrors.contains(.offline)
        featureUnavailable = !nonCancelled.isEmpty && nonCancelled.allSatisfy { ($0.1 as? IntegrationsClientError)?.isFeatureUnavailable == true }
        for (section, err) in results {
            guard !isCancellation(err) else { continue }
            if let err, let wire = err as? IntegrationsClientError, wire == .offline || wire.isFeatureUnavailable { sectionErrors[section] = nil }
            else if let err { sectionErrors[section] = IntegrationCopy.clientErrorMessage(err) }
            else { sectionErrors[section] = nil }
        }
    }

    private func applySuccesses(
        providers pRes: Result<[IntegrationProviderManifest], Error>,
        overview oRes: Result<IntegrationsOverviewPayload, Error>,
        status sRes: Result<IntegrationStatusSnapshot, Error>
    ) {
        if case .success(let list) = pRes { self.providers = list }
        if case .success(let payload) = oRes { self.connections = payload.connections; self.links = payload.links; self.hasSuccessfulOverview = true }
        if case .success(let snap) = sRes { self.status = snap }
    }

    private func announceCheckTransition() {
        let isActiveNow = (status.activeRun?.state.isActive == true) || activeProjectRuns.values.contains { $0.state.isActive }
        if isActiveNow && !wasCheckActive { postAnnouncement("Check started.") }
        else if !isActiveNow && wasCheckActive, let last = status.lastRun {
            postAnnouncement("Check finished. \(IntegrationCopy.checkSummary(counts: last.counts, runFailed: last.state == .failed)).")
        }
        wasCheckActive = isActiveNow
    }

    private func reconcileSelectedProject() {
        guard usesProjectPicker else { return }
        let validIDs = Set(linkedProjectGroups.map(\.id))
        if let selectedProjectFilterID, validIDs.contains(selectedProjectFilterID) { return }
        selectedProjectFilterID = linkedProjectGroups.first?.id
    }

    internal func postAnnouncement(_ message: String) { lastAnnouncement = message; announce(message) }
}

private func isCancellation(_ error: Error?) -> Bool {
    guard let error else { return false }
    if error is CancellationError { return true }
    if let wire = error as? IntegrationsClientError, wire == .cancelled { return true }
    return false
}
private extension Result { var failureError: Error? { if case .failure(let err) = self { return err }; return nil } }
private func captureResult<T: Sendable>(_ work: @Sendable () async throws -> T) async -> Result<T, Error> {
    do { return .success(try await work()) } catch { return .failure(error) }
}
