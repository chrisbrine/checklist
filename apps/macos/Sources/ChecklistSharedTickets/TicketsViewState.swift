import ChecklistSharedWeb
import ChecklistTicketIntents
import Foundation

/// Window-local state travels in the reply to an empty view request. The start
/// dictionary is copied to the URL, and the place note must never carry search.
package struct TicketsViewState: Equatable {
    let tab: String
    let query: TicketQuery
    let opened: [OpenedRecord]
    let expanded: [OpenedRecord]

    @MainActor
    package init(tab: String, window: any TicketWindow) {
        self.tab = tab
        query = window.query
        opened = window.opened
        expanded = (window as? any TicketPageWindow)?.expanded ?? []
    }

    package func fields(in projects: Set<PageID>) throws -> [String: String] {
        if let project = query.project, !projects.contains(PageID(project.rawValue)) { throw PageRefusal() }
        let stack = opened.filter { $0.kind != .project && projects.contains(PageID($0.project.rawValue)) }
        let groups = expanded.filter { projects.contains(PageID($0.project.rawValue)) }
        return [
            "tab": tab, "project": query.project?.rawValue ?? "",
            "query": try json(queryFields),
            "open": try json(stack.map { ["kind": $0.kind.rawValue, "project": $0.project.rawValue, "id": $0.id.rawValue] }),
            "openTriages": try json(groups.prefix(64).map { ["project": $0.project.rawValue, "id": $0.id.rawValue] }),
        ]
    }

    private var queryFields: [String: Any] {
        var result: [String: Any] = [
            "surface": query.surface.rawValue, "search": query.search, "status": query.status.rawValue,
            "grouping": query.grouping.rawValue, "order": query.order.rawValue, "tag_mode": query.tagMode.rawValue,
        ]
        let tags = query.tagIDs.isEmpty && query.tag != TicketID("all") ? [query.tag] : query.tagIDs
        result["tag_ids"] = tags.map(\.rawValue)
        result["project"] = query.project?.rawValue
        result["epic"] = query.epic?.rawValue
        result["triage"] = query.triage?.rawValue
        result["planned_assignee"] = query.plannedAssignee?.rawValue
        result["actual_assignee"] = query.actualAssignee?.rawValue
        result["source_provider"] = query.sourceProvider?.rawValue
        result["external_state"] = query.externalState?.rawValue
        return result
    }

    private func json(_ value: Any) throws -> String {
        let data = try JSONSerialization.data(withJSONObject: value, options: [.sortedKeys, .withoutEscapingSlashes])
        return String(decoding: data, as: UTF8.self)
    }
}

@MainActor
package protocol TicketPageWindow: TicketWindow {
    var activeTab: String? { get }
    var expanded: [OpenedRecord] { get }
    func rememberExpanded(_ records: [OpenedRecord])
    func prepareViews() async
    func removeView(_ intent: SavedViewIntent) async throws
    func cancelRemoval()
}

package extension TicketPageWindow {
    var activeTab: String? { nil }
}
