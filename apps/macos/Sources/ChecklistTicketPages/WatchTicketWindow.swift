import ChecklistListOptions
import ChecklistTicketIntents
import ChecklistTransport
import ChecklistWatchCore
import Foundation

/// Adapts `WatchModel` and `TicketViewPresets` to `TicketWindow` so filters, opened records,
/// and saved views remain shared between the Shared and Native pages without duplicating state.
@MainActor
package final class WatchTicketWindow: TicketWindow {
    private let watcher: WatchModel
    private let defaults: UserDefaults
    private var installationScope: InstallationScope?

    package init(watcher: WatchModel, defaults: UserDefaults = .standard) {
        self.watcher = watcher
        self.defaults = defaults
    }

    package func refreshScope(using client: ChecklistClient) async {
        installationScope = try? await client.currentScope()
    }

    package var query: TicketQuery {
        Self.toIntentQuery(watcher.query)
    }

    package var opened: [OpenedRecord] {
        watcher.navigation.entries.compactMap(Self.toOpenedRecord)
    }

    package func remember(_ query: TicketQuery, opened: [OpenedRecord]) {
        let nextQuery = Self.toWatchQuery(query, preserving: watcher.query)
        if watcher.query != nextQuery {
            watcher.setQuery(nextQuery)
        }
        syncOpened(opened)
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
        guard let scope = installationScope,
              let key = try? TicketViewPresets.preferenceKey(scope: scope, project: intent.project?.rawValue) else {
            return
        }
        var presets = TicketViewPresets.load(key, defaults: defaults)
        switch intent.action {
        case .apply: applyPreset(id: intent.id, presets: &presets, key: key)
        case .save: savePreset(name: intent.name, presets: &presets, key: key)
        case .update: updatePreset(id: intent.id, presets: &presets, key: key)
        case .defaults: applyProjectDefaults()
        case .remove, .list: break
        }
    }

    /// Removes a saved view only after explicit native confirmation (never directly on a page request).
    package func confirmRemoveSavedView(id: TicketID, project: TicketID?) {
        guard let scope = installationScope,
              let key = try? TicketViewPresets.preferenceKey(scope: scope, project: project?.rawValue),
              let uuid = UUID(uuidString: id.rawValue) else { return }
        var presets = TicketViewPresets.load(key, defaults: defaults)
        presets.remove(uuid)
        presets.save(key, defaults: defaults)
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
        guard let latest = opened.last else {
            if watcher.navigation.current != nil { watcher.close() }
            return
        }
        let target = Self.toDestination(latest)
        if watcher.navigation.current?.destination != target {
            watcher.open(target)
        }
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
