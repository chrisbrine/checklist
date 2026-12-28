// Reference behavior for the former Mac list. Keep the regression fixtures out of the app.
import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

struct TicketListSelection {
    private(set) var active = false
    private(set) var ids: Set<WatchID> = []
    private var start: WatchID?
    private var page: WatchTicketPage?
    private var interacting = false

    init() {}

    mutating func begin(on page: WatchTicketPage?) {
        active = true
        if !interacting { self.page = page }
    }

    mutating func holdUpdates(_ hold: Bool, on page: WatchTicketPage?) {
        interacting = hold
        if !active { self.page = hold ? page : nil }
    }

    private var holdsUpdates: Bool { active || interacting }

    mutating func toggle(_ id: WatchID, extendsRange: Bool, rows: [WatchID]) {
        if extendsRange, let start, let source = rows.firstIndex(of: start), let destination = rows.firstIndex(of: id) {
            let range = rows[min(source, destination)...max(source, destination)]
            let added = range.filter { !ids.contains($0) }.prefix(200 - ids.count)
            ids.formUnion(added)
        } else if ids.remove(id) == nil, ids.count < 200 {
            ids.insert(id)
        }
        start = id
    }

    mutating func observe(_ live: WatchTicketPage?) {
        guard holdsUpdates, let live, page == nil || page?.readID == live.readID else { return }
        page = live
    }

    mutating func apply(_ live: WatchTicketPage?) {
        page = live
        ids.formIntersection(live?.tasks.map(\.id) ?? [])
    }

    func heldPage(replacing live: WatchTicketPage?, projects: Set<OpaqueID>) -> WatchTicketPage? {
        guard holdsUpdates, let page, let live, live.readID != page.readID else { return nil }
        let scoped = Set((page.tasks + page.triages).map { $0.id.project.opaqueID })
        return scoped.isSubset(of: projects) ? page : nil
    }
}
