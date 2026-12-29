import ChecklistListOptions
import ChecklistSharedTickets
import ChecklistSharedWeb
import ChecklistTicketIntents
import ChecklistTransport
import ChecklistWatchCore
import Foundation
import Observation

/// Adapts `WatchModel` and `TicketViewPresets` to `TicketWindow` so filters, opened records,
/// and saved views survive a page reload or reconnect in the same window.
@MainActor @Observable
package final class WatchTicketWindow: TicketPageWindow {
    private let watcher: WatchModel
    private let defaults: UserDefaults
    private var installationScope: InstallationScope?
    private(set) var removal: SavedViewSummary?
    @ObservationIgnored private var confirmation: CheckedContinuation<Bool, Never>?
    @ObservationIgnored private var reported: TicketsViewState?

    package init(watcher: WatchModel, defaults: UserDefaults = .standard) {
        self.watcher = watcher
        self.defaults = defaults
    }

    package func prepareViews() async {
        installationScope = try? await watcher.client?.currentScope()
        reported = state
    }

    package var query: TicketQuery {
        if watcher.tab == .epics {
            return TicketQuery(project: watcher.selectedProject.map { TicketID($0.project) },
                               search: watcher.epicSearch, surface: watcher.includesArchivedEpics ? .closed : .current)
        }
        return Self.toIntentQuery(watcher.query)
    }

    package var opened: [OpenedRecord] {
        watcher.navigation.entries.compactMap(Self.toOpenedRecord)
    }

    package var activeTab: String? { watcher.tab == .epics ? "epics" : "tickets" }
    var state: TicketsViewState { TicketsViewState(tab: watcher.tab == .epics ? "epics" : "tickets", window: self) }

    func follow(_ commands: PageCommands, projects: [PageProject]) {
        let current = state
        guard current != reported,
              let fields = try? current.fields(in: Set(projects.map { PageID($0.id) })),
              let data = try? JSONEncoder().encode(fields) else { return }
        reported = current
        commands.ask(.select, String(decoding: data, as: UTF8.self))
    }

    package var expanded: [OpenedRecord] {
        guard watcher.tab == .tickets else { return [] }
        return watcher.expandedTriages.sorted { ($0.project, $0.id) < ($1.project, $1.id) }.map {
            OpenedRecord(project: TicketID($0.project), id: TicketID($0.id), kind: .triage)
        }
    }

    package func rememberExpanded(_ records: [OpenedRecord]) {
        let next = Set(records.map { WatchID($0.project.rawValue, $0.id.rawValue) })
        for id in watcher.expandedTriages.symmetricDifference(next) { watcher.toggle(id) }
        reported = state
    }

    package func remember(_ query: TicketQuery, opened: [OpenedRecord]) {
        if watcher.tab == .epics {
            watcher.setEpicSearch(query.search)
            watcher.setIncludesArchivedEpics(query.surface == .closed || query.surface == .archived)
        } else {
            watcher.setQuery(Self.toWatchQuery(query, preserving: watcher.query))
        }
        syncOpened(opened)
        reported = state
    }

    package func savedViews(for project: TicketID?) -> [SavedViewSummary] {
        guard let scope = installationScope,
              let key = try? TicketViewPresets.preferenceKey(scope: scope, project: project?.rawValue) else {
            return []
        }
        let presets = TicketViewPresets.load(key, defaults: defaults)
        return presets.views.map { preset in
            SavedViewSummary(id: TicketID(preset.id.uuidString), name: preset.name, isActive: presets.active == preset.id)
        }
    }

    package func applySavedView(_ intent: SavedViewIntent) {
        guard intent.project == query.project, let scope = installationScope,
              let key = try? TicketViewPresets.preferenceKey(scope: scope, project: intent.project?.rawValue) else {
            return
        }
        var presets = TicketViewPresets.load(key, defaults: defaults)
        switch intent.action {
        case .apply: applyPreset(id: intent.id, presets: &presets, key: key)
        case .save: savePreset(name: intent.name, presets: &presets, key: key)
        case .update: updatePreset(id: intent.id, presets: &presets, key: key)
        case .defaults:
            presets.active = nil
            presets.save(key, defaults: defaults)
            applyProjectDefaults()
        case .remove, .list: break
        }
        reported = state
    }

    package func removeView(_ intent: SavedViewIntent) async throws {
        guard confirmation == nil, let scope = installationScope, let id = intent.id,
              let uuid = UUID(uuidString: id.rawValue), intent.project == query.project,
              let view = savedViews(for: intent.project).first(where: { $0.id == id }) else { throw PageRefusal() }
        guard await confirmRemoval(view), try await watcher.client?.currentScope() == scope,
              !Task.isCancelled, intent.project == query.project else { throw PageRefusal() }
        try removePreset(uuid, view: view, scope: scope)
    }

    private func confirmRemoval(_ view: SavedViewSummary) async -> Bool {
        await withCheckedContinuation { reply in
            confirmation = reply
            removal = view
        }
    }

    private func removePreset(_ uuid: UUID, view: SavedViewSummary, scope: InstallationScope) throws {
        let key = try TicketViewPresets.preferenceKey(scope: scope, project: query.project?.rawValue)
        var presets = TicketViewPresets.load(key, defaults: defaults)
        guard presets.views.contains(where: { $0.id == uuid && $0.name == view.name }) else { throw PageRefusal() }
        presets.remove(uuid)
        presets.save(key, defaults: defaults)
    }

    package func cancelRemoval() { answerRemoval(false) }

    func answerRemoval(_ accepted: Bool) {
        removal = nil
        confirmation?.resume(returning: accepted)
        confirmation = nil
    }

    private func applyPreset(id: TicketID?, presets: inout TicketViewPresets, key: String) {
        guard let uuid = id.flatMap({ UUID(uuidString: $0.rawValue) }),
              let preset = presets.views.first(where: { $0.id == uuid }),
              let restored = watcher.query.restoring(preset.query) else { return }
        presets.active = uuid
        presets.save(key, defaults: defaults)
        watcher.setQuery(restored)
    }

    private func savePreset(name: String?, presets: inout TicketViewPresets, key: String) {
        guard let name else { return }
        presets.add(name, query: watcher.query)
        presets.save(key, defaults: defaults)
    }

    private func updatePreset(id: TicketID?, presets: inout TicketViewPresets, key: String) {
        guard let uuid = id.flatMap({ UUID(uuidString: $0.rawValue) }) else { return }
        presets.update(watcher.query, id: uuid)
        presets.save(key, defaults: defaults)
    }

    private func applyProjectDefaults() {
        var reset = watcher.query.resetTicketFilters
        reset.applyDisplayDefaults(watcher.project?.value)
        watcher.setQuery(reset)
    }

    private func syncOpened(_ opened: [OpenedRecord]) {
        let targets = opened.map(Self.toDestination)
        let current = watcher.navigation.entries.map(\.destination)
        let shared = zip(current, targets).prefix { $0 == $1 }.count
        if shared == 0, !current.isEmpty { watcher.close() }
        else { for _ in current.dropFirst(shared) { watcher.back() } }
        for target in targets.dropFirst(shared) { watcher.open(target) }
    }

    static func toIntentQuery(_ source: WatchQuery) -> TicketQuery {
        var result = TicketQuery(
            project: source.project.map(TicketID.init),
            search: source.text,
            surface: mapSurface(source.surface)
        )
        result.status = TicketID(source.status)
        result.tag = TicketID(source.tag)
        result.tagIDs = source.tagIDs.map(TicketID.init)
        result.tagMode = TicketTagMatchMode(rawValue: source.tagMode.rawValue) ?? .any
        result.grouping = TicketGroupingMode(rawValue: source.grouping.rawValue) ?? .status
        result.order = TicketOrderMode(rawValue: source.order.rawValue) ?? .manual
        result.epic = source.epic.map(TicketID.init)
        result.triage = source.triage.map(TicketID.init)
        result.plannedAssignee = source.plannedAssignee.map(TicketID.init)
        result.actualAssignee = source.actualAssignee.map(TicketID.init)
        result.sourceProvider = source.sourceProvider.map(TicketID.init)
        result.externalState = source.externalState.map(TicketID.init)
        return result
    }

    static func toWatchQuery(_ source: TicketQuery, preserving base: WatchQuery) -> WatchQuery {
        var next = base
        next.project = source.project?.rawValue
        next.text = source.search
        next.surface = mapWatchSurface(source.surface)
        next.status = source.status.rawValue
        next.tag = source.tag.rawValue
        next.tagIDs = source.tagIDs.map(\.rawValue)
        next.tagMode = WatchTagMode(rawValue: source.tagMode.rawValue) ?? .any
        next.grouping = WatchTicketGrouping(rawValue: source.grouping.rawValue) ?? .status
        next.order = WatchTicketOrder(rawValue: source.order.rawValue) ?? .manual
        next.epic = source.epic?.rawValue
        next.triage = source.triage?.rawValue
        next.plannedAssignee = source.plannedAssignee?.rawValue
        next.actualAssignee = source.actualAssignee?.rawValue
        next.sourceProvider = source.sourceProvider?.rawValue
        next.externalState = source.externalState?.rawValue
        return next
    }

    private static func mapSurface(_ surface: WatchTicketSurface) -> TicketSurfaceMode {
        switch surface {
        case .current: .current
        case .closed: .closed
        case .done: .done
        case .canceled: .canceled
        case .archived: .archived
        case .trash: .trash
        }
    }

    private static func mapWatchSurface(_ surface: TicketSurfaceMode) -> WatchTicketSurface {
        switch surface {
        case .current: .current
        case .closed: .closed
        case .done: .done
        case .canceled: .canceled
        case .archived: .archived
        case .trash: .trash
        }
    }

    private static func toOpenedRecord(_ entry: WatchNavigation.Entry) -> OpenedRecord? {
        switch entry.destination {
        case .ticket(let id): OpenedRecord(project: TicketID(id.project), id: TicketID(id.id), kind: .ticket)
        case .triage(let id): OpenedRecord(project: TicketID(id.project), id: TicketID(id.id), kind: .triage)
        case .batch(let id): OpenedRecord(project: TicketID(id.project), id: TicketID(id.id), kind: .batch)
        case .epic(let id): OpenedRecord(project: TicketID(id.project), id: TicketID(id.id), kind: .epic)
        case .project(let id): OpenedRecord(project: TicketID(id.project), id: TicketID(id.id), kind: .project)
        case .evidence: nil
        }
    }

    private static func toDestination(_ record: OpenedRecord) -> WatchDestination {
        let id = WatchID(record.project.rawValue, record.id.rawValue)
        switch record.kind {
        case .ticket: return .ticket(id)
        case .triage: return .triage(id)
        case .batch: return .batch(id)
        case .epic: return .epic(id)
        case .project: return .project(id)
        }
    }
}
