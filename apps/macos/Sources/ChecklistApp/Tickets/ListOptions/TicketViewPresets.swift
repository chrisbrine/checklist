import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package struct TicketViewPreset: Codable, Identifiable, Equatable {
    package let id: UUID
    package var name: String
    package var query: WatchQuery
}

package struct TicketViewPresets: Codable {
    package private(set) var views: [TicketViewPreset] = []
    package var active: UUID?

    package init() {}

    package var activeView: TicketViewPreset? { views.first { $0.id == active } }
    package var canAdd: Bool { views.count < 10 }

    package mutating func add(_ name: String, query: WatchQuery) {
        let title = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard canAdd, !title.isEmpty, title.count <= 80 else { return }
        let preset = TicketViewPreset(id: UUID(), name: title, query: query)
        views.append(preset)
        active = preset.id
    }

    package mutating func update(_ query: WatchQuery, id: UUID) {
        guard let index = views.firstIndex(where: { $0.id == id }) else { return }
        views[index].query = query
    }

    package mutating func remove(_ id: UUID) {
        views.removeAll { $0.id == id }
        if active == id { active = nil }
    }

    package static func preferenceKey(scope: InstallationScope, project: String?) throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let identity = try encoder.encode(scope)
        var parts = identity
        parts.append(0)
        if let project { parts.append(contentsOf: project.utf8) }
        return "ticket-list-presets." + parts.ownerDigest
    }

    package static func load(_ key: String, defaults: UserDefaults = .standard) -> Self {
        guard let bytes = defaults.data(forKey: key),
              let saved = try? JSONDecoder().decode(Self.self, from: bytes), saved.views.count <= 10 else { return .init() }
        return saved
    }

    package func save(_ key: String, defaults: UserDefaults = .standard) {
        if let bytes = try? JSONEncoder().encode(self) { defaults.set(bytes, forKey: key) }
    }
}

extension WatchQuery {
    package var resetTicketFilters: Self {
        var next = Self(project: project)
        next.surface = surface
        next.order = order
        next.grouping = grouping
        next.locale = locale
        return next
    }

    package func restoring(_ saved: Self) -> Self? {
        guard project.opaqueID == saved.project.opaqueID else { return nil }
        var result = saved
        result.locale = locale
        return result
    }
}
