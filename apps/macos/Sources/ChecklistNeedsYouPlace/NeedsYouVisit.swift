import ChecklistEvidence
import ChecklistNeedsYou
import ChecklistOwner
import ChecklistSharedWeb
import ChecklistTransport
import Foundation
import Observation

/// Where a count leads. It has no single request, so it has a rule. Both pages follow it.
package enum NeedsYouArrival: Equatable {
    case request(RequestTarget), row(RequestTarget), tickets, nothing

    /// `kept`: the request that this window had open, when it is still open. `rows`: the open ones, `count` of them in all.
    package static func of(kept: RequestTarget?, rows: [InboxEntry], count: Int, tickets: Int) -> Self {
        if let kept { return .request(kept) }
        if count == 1, let only = rows.first.flatMap(target) { return .request(only) }
        let waiting = rows.filter { target($0) != nil }
        if let first = (waiting.first(where: \.blocking) ?? waiting.first).flatMap(target) { return .row(first) }
        return count == 0 && tickets > 0 ? .tickets : .nothing
    }

    /// A key approval has no request, and it stays in the native list.
    static func target(_ entry: InboxEntry) -> RequestTarget? {
        guard let project = entry.id.project, [.request, .review].contains(entry.id.kind) else { return nil }
        let review = entry.id.kind == .review ? entry.id.id : nil
        return RequestTarget(project: project.opaqueID, request: (entry.record["request_id"].string ?? entry.id.id).opaqueID,
                             review: review.opaqueID)
    }
}

/// What one window remembers about Needs You, on both pages: which page, which request, and what still has to open.
@MainActor @Observable
package final class NeedsYouVisit {
    enum Wish: Equatable { case count, link(RequestTarget?) }

    package let preference: PagePreference
    /// The request that the window shows, or showed last.
    package internal(set) var open: RequestTarget?
    package internal(set) var notice: String?
    private var wish: Wish?
    /// Rises with every wish.
    private(set) var turn = 0
    /// What the native page follows, and what the shared page still has to hear.
    private(set) var link: OwnerInboxLink?
    private(set) var call: OwnerInboxLink?
    /// The review of an alert. The request can belong to another one by now.
    private(set) var expected: RequestTarget?

    package init(window: UUID?, defaults: UserDefaults) {
        preference = PagePreference(window: window, defaults: defaults, page: "needs-you")
    }

    /// The owner pressed a count: in the sidebar, with ⌘2 or in the Dock menu.
    package func arrive() { want(.count) }

    /// An alert, a backup link or a note leads to one request. An alert of an older release can lack it.
    package func follow(_ target: RequestTarget?) { want(.link(target)) }

    private func want(_ next: Wish) {
        (wish, notice) = (next, nil)
        turn += 1
    }

    func takeWish() -> Wish? {
        defer { wish = nil }
        return wish
    }

    func takeCall() -> OwnerInboxLink? {
        defer { call = nil }
        return call
    }

    private func lead(_ next: OwnerInboxLink?) { (link, call) = (next, next) }

    func lead(to arrival: NeedsYouArrival) {
        switch arrival {
        case .request(let target): show(target)
        case .row(let target): lead(OwnerInboxLink(arrival: .row(target)))
        case .tickets: lead(OwnerInboxLink(arrival: .tickets))
        case .nothing: break
        }
    }

    /// Both pages open the same request, also after a switch and after the shared page failed.
    func show(_ target: RequestTarget) {
        (open, expected) = (target, target.review == nil ? nil : target)
        lead(OwnerInboxTarget(project: target.project.rawValue, request: target.request.rawValue, review: target.review?.rawValue)
            .map { OwnerInboxLink(target: $0) })
    }

    /// The app read the request. It can belong to another review than the alert said.
    func opened(_ desk: RequestDesk) {
        open = desk.target
        guard let expected, expected.project == desk.target.project, expected.request == desk.target.request else { return }
        if desk.review != nil, desk.review != expected.review { notice = "This request changed since the alert." }
        self.expected = nil
    }
}

extension NeedsYouVisit {
    /// Reads what is open now and then decides. A failed read leaves the page as it is.
    func arrival(_ client: ChecklistClient, visible: Set<OpaqueID>?) async -> NeedsYouArrival {
        do {
            let page = try await OwnerInboxPage.read(client, status: .open, namespace: "needs-you-arrival")
            let rows = page.entries.filter { entry in visible.map { $0.contains((entry.id.project ?? "").opaqueID) } ?? true }
            let kept = await stillOpen(client, rows: rows)
            let tickets = page.actionableCount == 0 ? try await currentOwnerTicketCount(using: client) : 0
            return .of(kept: kept, rows: rows, count: page.actionableCount, tickets: tickets)
        } catch { return .nothing }
    }

    private func stillOpen(_ client: ChecklistClient, rows: [InboxEntry]) async -> RequestTarget? {
        guard let open else { return nil }
        if rows.compactMap(NeedsYouArrival.target).contains(where: { $0.project == open.project && $0.request == open.request }) { return open }
        let path = ["v1", "projects", open.project.rawValue, "requests", open.request.rawValue]
        guard let row = try? await client.ownerRead(path, project: open.project.rawValue, namespace: "needs-you-arrival") else { return nil }
        let request = row["request"] == .null ? row : row["request"]
        let isClosed = ["answered", "canceled", "cancelled"].contains(request["state"].string ?? "")
        return !isClosed && request["owner_snoozed"].bool != true ? open : nil
    }
}
