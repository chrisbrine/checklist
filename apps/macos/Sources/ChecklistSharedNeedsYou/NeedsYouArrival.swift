import ChecklistSharedWeb
import Foundation

/// One page of the open requests, in the order of the list that the window shows. `count`: all of them.
package struct NeedsYouWaiting: Sendable {
    package typealias Row = (request: NeedsYouRequest, blocks: Bool)
    let rows: [Row]
    let count: Int
    let next: String?
    package init(_ rows: [Row], count: Int, next: String?) { (self.rows, self.count, self.next) = (rows, count, next) }
}

/// Where a count leads. It has no single request, so it has a rule. Both pages follow it, each with its own list.
package enum NeedsYouArrival: Equatable, Sendable {
    case request(NeedsYouRequest), row(NeedsYouRequest), list, tickets

    /// `kept`: the request that this window had open, when it is still open. `sees`: whether this window may read it. `page` reads the
    /// list from its start or from a cursor on. The first request that blocks work can stand on any page, so the reads go on until
    /// it is found or the list ends.
    @MainActor
    package static func find(kept: NeedsYouRequest?, sees: (NeedsYouRequest) -> Bool, tickets: @MainActor () async throws -> Int,
                             page: @MainActor (String?) async throws -> NeedsYouWaiting) async throws -> Self {
        if let kept { return .request(kept) }
        var part = try await page(nil), first: NeedsYouRequest?, seen = Set<PageID>()
        if part.count == 0 { return try await tickets() > 0 ? .tickets : .list }
        if part.count == 1, let only = part.rows.first, sees(only.request) { return .request(only.request) }
        while true {
            let rows = part.rows.filter { sees($0.request) }
            if let blocker = rows.first(where: { $0.blocks }) { return .row(blocker.request) }
            first = first ?? rows.first?.request
            guard let next = part.next, seen.insert(PageID(next)).inserted else { return first.map { .row($0) } ?? .list }
            part = try await page(next)
        }
    }
}
