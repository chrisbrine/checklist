import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

struct WorkspaceWindowNavigation: Codable, Equatable {
    let destination: WorkspaceDestination
    let project: OpaqueID?
    let tab: String
    let filters: WatchQuery
    let detail: WorkspaceWindowDetail?

    @MainActor init(destination: WorkspaceDestination, watcher: WatchModel) {
        self.destination = destination
        project = watcher.selectedProject?.project.opaqueID
        tab = watcher.tab.rawValue
        var filters = watcher.query
        // Keep selected facets and sorting. Arbitrary search text is only window-local memory.
        filters.text = ""
        self.filters = filters
        detail = watcher.navigation.current.flatMap(WorkspaceWindowDetail.init)
    }

    @MainActor func restore(_ watcher: WatchModel, visibleProjects: [WatchRow]) -> WorkspaceDestination {
        let selected = visibleProjects.first { $0.id.project.opaqueID == project }
        guard project == nil || selected != nil else { return .tickets }
        watcher.selectProject(selected?.id)
        if let tab = WatchTab(rawValue: tab) { watcher.selectTab(tab) }
        if watcher.tab == .tickets {
            var query = filters
            query.project = selected?.id.project
            watcher.setQuery(query)
        }
        if destination == .tickets, let detail, visibleProjects.contains(where: detail.isVisible) {
            watcher.open(detail.route)
            if let panel = TicketPanel(rawValue: detail.panel) { watcher.setPanel(panel) }
        }
        return destination
    }
}

struct WorkspaceWindowDetail: Codable, Equatable {
    private enum Kind: String, Codable { case ticket, triage, batch, epic, project }

    private let kind: Kind
    private let project: OpaqueID
    private let record: OpaqueID
    let panel: String

    init?(_ entry: WatchNavigation.Entry) {
        switch entry.destination {
        case .ticket: kind = .ticket
        case .triage: kind = .triage
        case .batch: kind = .batch
        case .epic: kind = .epic
        case .project: kind = .project
        case .evidence: return nil
        }
        project = entry.destination.id.project.opaqueID
        record = entry.destination.id.id.opaqueID
        panel = entry.panel.rawValue
    }

    func isVisible(in row: WatchRow) -> Bool { row.id.project.opaqueID == project }

    var route: WatchDestination {
        let id = WatchID(project.rawValue, record.rawValue)
        return switch kind {
        case .ticket: .ticket(id)
        case .triage: .triage(id)
        case .batch: .batch(id)
        case .epic: .epic(id)
        case .project: .project(id)
        }
    }
}

struct WorkspaceWindowSnapshot: Codable, Equatable {
    let installation: InstallationScope
    let navigation: WorkspaceWindowNavigation

    static func read(_ data: Data?, installation: InstallationScope) -> WorkspaceWindowNavigation? {
        guard let data, let snapshot = try? JSONDecoder().decode(Self.self, from: data),
              snapshot.installation == installation else { return nil }
        return snapshot.navigation
    }
}
