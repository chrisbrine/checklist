import ChecklistOwner
import ChecklistOverview
import ChecklistTransport
import Foundation
import Observation

@MainActor @Observable
package final class AgentsModel {
    package private(set) var coverage = AgentCoverage(project: nil, generation: nil)
    private var rosterSource = AgentRosterPages()
    var roster: AgentPaging<AgentRosterEntry> { rosterSource.paging }
    package private(set) var selection: AgentSelection?
    package private(set) var overview: AgentSessionOverview?
    package private(set) var received = AgentPaging<AgentMessage>()
    package private(set) var includeQuiet = false
    package private(set) var issue: String?
    package private(set) var overviewIssue: String?
    package private(set) var loading = false
    package private(set) var overviewLoading = false

    @ObservationIgnored private let windowID: UUID?
    @ObservationIgnored private let now: @Sendable () -> Date
    @ObservationIgnored private var client: ChecklistClient?
    @ObservationIgnored private var rosterTask: Task<Void, Never>?
    @ObservationIgnored private var overviewTask: Task<Void, Never>?
    @ObservationIgnored private var rosterStamp = UUID()
    @ObservationIgnored private var overviewStamp = UUID()
    @ObservationIgnored private var revoked: Set<OpaqueID> = []
    @ObservationIgnored private var legacyOverview = false

    package init(windowID: UUID? = nil, now: @escaping @Sendable () -> Date = { .now }) {
        self.windowID = windowID
        self.now = now
    }

    package var session: AgentSession? { overview?.agent.session }

    package func show(_ client: ChecklistClient, coverage: AgentCoverage) {
        guard self.client !== client || self.coverage != coverage else { return }
        if self.client !== client { revoked = [] }
        resetRoster()
        closeSession()
        self.client = client
        self.coverage = coverage
        refresh()
    }

    package func hide() {
        resetRoster()
        closeSession()
        client = nil
    }

    package func setIncludeQuiet(_ value: Bool) {
        guard includeQuiet != value else { return }
        includeQuiet = value
        if !value && selection?.agent.active == false { closeSession() }
        rosterSource = .init(legacy: rosterSource.legacy)
        startRoster(.first, probe: false)
    }

    package func refresh() { startRoster(.first, probe: true, refreshSelection: true) }

    package func pageRoster(_ move: AgentPageMove) {
        guard move != .next || roster.page?.next != nil, move != .previous || !roster.back.isEmpty else { return }
        startRoster(move, probe: false)
    }

    package func open(_ agent: AgentRosterAgent, projectID: String) {
        guard let selected = candidate(agent.session.identity, in: projectID) else { return }
        closeSession()
        selection = selected
        startOverview()
    }

    package func closeSession() {
        overviewStamp = UUID()
        overviewTask?.cancel()
        overviewTask = nil
        selection = nil
        overview = nil
        received = .init()
        overviewIssue = nil
        overviewLoading = false
        legacyOverview = false
    }

    package func pageReceived(_ move: AgentPageMove) {
        guard move != .next || received.page?.next != nil, move != .previous || !received.back.isEmpty else { return }
        startOverview(notes: move)
    }

    package func messageText(_ message: AgentMessage.ID, session: String, coverage: AgentCoverage) async throws -> String {
        guard self.coverage == coverage, let selected = selection, selected.session.identity == session.opaqueID else {
            throw CancellationError()
        }
        return try await messageText(message, selection: selected)
    }

    package func messageText(_ message: AgentMessage.ID, selection selected: AgentSelection) async throws -> String {
        guard let client, mayPreview(message, in: selected) else { throw CancellationError() }
        let stamp = overviewStamp
        let grant = coverage.grant(message.project)
        let reads = AgentReads(client: client, windowID: windowID)
        let text = try await reads.messageText(session: selected.sessionID, message: message, generation: grant)
        try Task.checkCancellation()
        guard self.client === client, stamp == overviewStamp, mayPreview(message, in: selected) else {
            throw CancellationError()
        }
        return text
    }

    private func mayPreview(_ message: AgentMessage.ID, in selected: AgentSelection) -> Bool {
        selection == selected && selected.project.identity == message.projectID && permitted(selected.projectID) &&
            received.page?.rows.contains(where: { $0.id == message }) == true
    }

    private func candidate(_ id: OpaqueID, in projectID: String) -> AgentSelection? {
        guard permitted(projectID) else { return nil }
        return roster.page?.rows.first(where: { $0.id == AgentRosterRowID(projectID, id.rawValue) })?.selection
    }

    private func permitted(_ project: String) -> Bool { coverage.covers(project) && !revoked.contains(project.opaqueID) }

    private func resetRoster() {
        rosterStamp = UUID()
        rosterTask?.cancel()
        rosterTask = nil
        rosterSource = .init()
        issue = nil
        loading = false
    }

    private func invalidate(bootstrap: Bool, removing removals: [String]) {
        if bootstrap { revoked = [] }
        revoked.formUnion(removals.map(\.opaqueID))
        resetRoster()
        if bootstrap || selection.map({ !permitted($0.projectID) }) == true { closeSession() }
        if let project = coverage.project, !permitted(project) { issue = "Project access was revoked." }
    }
}

extension AgentsModel {
    package func reconcile(_ bootstrap: WorkspaceBootstrap?, changes: [ResourceInvalidation],
                   generation: ReconciliationGeneration, client: ChecklistClient) async throws {
        guard self.client === client else { return }
        let removals = changes.filter { ["grant_revoked", "scope_revoked"].contains($0.kind) }.compactMap(\.projectID)
        if bootstrap != nil || !removals.isEmpty {
            try generation.publish { invalidate(bootstrap: bootstrap != nil, removing: removals) }
        }
        let matching = changes.filter { change in
            coverage.project == nil || change.projectID == nil || change.projectID.opaqueID == coverage.project.opaqueID
        }
        let notesOnly = !matching.isEmpty && matching.allSatisfy { ["delivery", "message"].contains($0.entityKind ?? "") }
        if bootstrap != nil || !removals.isEmpty || matching.contains(where: Self.changesRoster) {
            let stamp = beginRoster()
            try await load(.roster(.first, probe: false), client: client, stamp: stamp, generation: generation)
        }
        if selection != nil && (notesOnly || bootstrap != nil || matching.contains(where: Self.changesRoster)) {
            let stamp = beginOverview()
            try await load(.overview(nil), client: client, stamp: stamp, generation: generation)
        }
    }

    nonisolated private static func changesRoster(_ change: ResourceInvalidation) -> Bool {
        ["session", "claim", "attempt", "task", "ticket", "status", "triage", "orchestrator", "grant", "machine", "project"]
            .contains(change.entityKind ?? "") || change.entityKind == nil
    }

    private func beginRoster() -> UUID {
        rosterTask?.cancel()
        rosterStamp = UUID()
        return rosterStamp
    }

    private func startRoster(_ move: AgentPageMove, probe: Bool, refreshSelection: Bool = false) {
        guard let client else { return }
        let stamp = beginRoster()
        rosterTask = Task { [weak self] in
            guard let self else { return }
            try? await load(.roster(move, probe: probe), client: client, stamp: stamp, generation: nil)
            if refreshSelection && rosterStamp == stamp && !Task.isCancelled { startOverview() }
        }
    }

    private enum Read {
        case roster(AgentPageMove, probe: Bool)
        case overview(AgentPageMove?)

        var details: Bool {
            if case .overview = self { return true }
            return false
        }
    }

    private func load(
        _ read: Read, client: ChecklistClient, stamp: UUID,
        generation: ReconciliationGeneration?
    ) async throws {
        let scope = coverage.excluding(revoked)
        let selected = selection
        let project = read.details ? selected?.projectID : scope.project
        guard current(read, client: client, stamp: stamp, selected: selected),
              project.map(permitted) != false else { return }
        try publish(generation) { markLoading(read) }
        do {
            switch read {
            case .roster(let move, let probe):
                let reads = AgentRosterReads(
                    client: client,
                    windowID: windowID
                )
                let result = try await rosterPage(
                    move,
                    probe: probe,
                    reads: reads,
                    coverage: scope
                )
                guard current(read, client: client, stamp: stamp, selected: selected) else { return }
                try publish(generation) {
                    applyRoster(result)
                }
            case .overview(let notes):
                guard let selected else { return }
                let result = try await overviewPage(
                    notes,
                    client: client,
                    selection: selected,
                    scope: scope
                )
                guard current(read, client: client, stamp: stamp, selected: selected) else { return }
                try publish(generation) {
                    applyOverview(result)
                }
            }
        } catch is CancellationError {
            try Task.checkCancellation()
        } catch {
            guard current(read, client: client, stamp: stamp, selected: selected) else { return }
            let stale = WatchIssue(error) == .stale
            try publish(generation) {
                fail(read, error: error, stale: stale)
            }
            try propagateStale(error, stale: stale, generation: generation)
        }
    }

    private func current(_ read: Read, client: ChecklistClient, stamp: UUID, selected: AgentSelection?) -> Bool {
        guard self.client === client else { return false }
        if read.details { return overviewStamp == stamp && selection == selected && selected != nil }
        return rosterStamp == stamp
    }

    private func markLoading(_ read: Read) {
        if read.details {
            overviewLoading = true
            overviewIssue = nil
        } else {
            loading = true
            issue = nil
        }
    }

    private func fail(_ read: Read, error: any Error, stale: Bool) {
        if read.details { overviewFailed(error, stale: stale) }
        else { rosterFailed(error, stale: stale) }
    }

    private func propagateStale(_ error: any Error, stale: Bool, generation: ReconciliationGeneration?) throws {
        if generation != nil && stale { throw error }
    }

    private func rosterPage(_ move: AgentPageMove, probe: Bool, reads: AgentRosterReads,
                            coverage: AgentCoverage) async throws -> AgentRosterPages {
        let quiet = includeQuiet
        let legacy = AgentReads(client: reads.client, windowID: windowID)
        let compatible = LegacyAgentRoster(reads: legacy, coverage: coverage, now: now())
        return try await rosterSource.fetch(move, probe: probe) {
            try await reads.roster(coverage, includeQuiet: quiet, cursor: $0)
        } fallback: {
            try await compatible.projects(includeQuiet: quiet)
        }
    }

    private func applyRoster(_ result: AgentRosterPages) {
        rosterSource = result
        if !result.legacy { legacyOverview = false }
        loading = false
        guard let selected = selection, result.legacy else { return }
        let id = AgentRosterRowID(selected.projectID, selected.sessionID)
        if let entry = result.entries.first(where: { $0.id == id }) { selection = entry.selection }
        else { closeSession() }
    }

    private func rosterFailed(_ error: any Error, stale: Bool) {
        loading = false
        issue = ownerIssue(error)
        if !stale {
            rosterSource = .init()
            closeSession()
        }
    }
}

extension AgentsModel {
    private func beginOverview() -> UUID {
        overviewTask?.cancel()
        overviewStamp = UUID()
        return overviewStamp
    }

    private func startOverview(notes: AgentPageMove? = nil) {
        guard let client, selection != nil else { return }
        let stamp = beginOverview()
        overviewTask = Task { [weak self] in
            try? await self?.load(.overview(notes), client: client, stamp: stamp, generation: nil)
        }
    }

    private struct OverviewResult {
        let overview: AgentSessionOverview?
        let notes: AgentPaging<AgentMessage>
        let usedLegacy: Bool
    }

    private func overviewPage(_ move: AgentPageMove?, client: ChecklistClient, selection: AgentSelection,
                              scope: AgentCoverage) async throws -> OverviewResult {
        var notes = received
        if let move {
            let reads = AgentReads(client: client, windowID: windowID)
            try await notes.fetch(move) {
                try await reads.received(session: selection.sessionID, project: selection.projectID, cursor: $0,
                                         generation: scope.grant(selection.projectID))
            }
            return .init(overview: overview, notes: notes, usedLegacy: legacyOverview)
        }
        let (detail, fallback) = try await sessionOverview(client: client, selection: selection, scope: scope)
        notes.set(detail.received, move: .first, cursor: nil)
        return .init(overview: detail, notes: notes, usedLegacy: fallback)
    }

    private func sessionOverview(client: ChecklistClient, selection: AgentSelection,
                                 scope: AgentCoverage) async throws -> (AgentSessionOverview, Bool) {
        let legacy = rosterSource.legacy
        do {
            if !legacy || !legacyOverview {
                let reads = AgentRosterReads(client: client, windowID: windowID)
                return (try await reads.overview(selection, coverage: scope), false)
            }
        } catch let error as ClientError where legacy && error.isUnavailableProjection {}
        let reads = AgentReads(client: client, windowID: windowID)
        let notes = try await reads.received(session: selection.sessionID, project: selection.projectID, cursor: nil,
                                             generation: scope.grant(selection.projectID))
        return (.init(agent: selection.agent, computer: selection.computer, project: selection.project, received: notes), true)
    }

    private func applyOverview(_ result: OverviewResult) {
        overview = result.overview
        received = result.notes
        legacyOverview = result.usedLegacy
        overviewLoading = false
    }

    private func overviewFailed(_ error: any Error, stale: Bool) {
        overviewLoading = false
        overviewIssue = ownerIssue(error)
        if !stale {
            overview = nil
            received = .init()
        }
    }

    private func publish(_ generation: ReconciliationGeneration?, _ body: () -> Void) throws {
        try Task.checkCancellation()
        if let generation { try generation.publish(body) }
        else { body() }
    }
}
