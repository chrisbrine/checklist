import ChecklistEvidence
import ChecklistNeedsYou
import ChecklistOwner
import ChecklistSharedNeedsYou
import ChecklistSharedWeb
import ChecklistTransport
import Foundation
import Observation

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

    /// An Overview search goes straight to a list. It must never run count arrival or reopen a previous alert.
    package func list(project: String?, query: String?) {
        (open, expected, notice, wish, turn) = (nil, nil, nil, nil, turn + 1)
        lead(OwnerInboxLink(arrival: .filtered(project: project.opaqueID, query: query ?? "")))
    }

    func switched() {
        if let open { show(open) }
        else if case .filtered = link?.arrival { call = link }
    }

    /// An alert, a backup link or a note leads to one request. An alert of an older release can lack it.
    package func follow(_ target: RequestTarget?) { want(.link(target)) }

    private func want(_ next: Wish) { (wish, notice, turn) = (next, nil, turn + 1) }

    func takeWish() -> Wish? {
        defer { wish = nil }
        return wish
    }

    func takeCall() -> OwnerInboxLink? {
        defer { call = nil }
        return call
    }

    private func lead(_ next: OwnerInboxLink?) { (link, call) = (next, next) }

    /// Nothing: the app could not read what is open. Then the window stays as it is and says so.
    func lead(to arrival: NeedsYouArrival?) {
        guard let arrival else { notice = "Checklist could not read what needs you. Try again."; return }
        if case .request(let request) = arrival { return show(request.target) }
        (open, expected) = (nil, nil)
        switch arrival {
        case .row(let request): lead(OwnerInboxLink(arrival: .row(request.target)))
        case .tickets: lead(OwnerInboxLink(arrival: .tickets))
        default: lead(OwnerInboxLink(arrival: .requests))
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
    /// Reads what is open now in the list that the window shows, once more when it changed meanwhile. Nothing: it could not be read.
    func arrival(_ client: ChecklistClient, visible: Set<OpaqueID>?, shared: Bool) async -> NeedsYouArrival? {
        let sees: (NeedsYouRequest) -> Bool = { visible?.contains($0.target.project) ?? true }
        for _ in 0..<2 {
            do {
                let before = open.flatMap { sees($0.shared) ? $0 : nil }, isKept = if let before { try await isOpen(before, client) } else { false }
                return try await NeedsYouArrival.find(kept: isKept ? before?.shared : nil, sees: sees, tickets: { try await currentOwnerTicketCount(using: client) }) {
                    try await shared ? sharedPart(client, from: $0) : nativePart(client, from: $0)
                }
            } catch ClientError.refused(_, "CURSOR_RESET") { continue } catch { return nil }
        }
        return nil
    }

    /// The native list goes by project. A key approval has no request, and it stays there.
    private func nativePart(_ client: ChecklistClient, from cursor: String?) async throws -> NeedsYouWaiting {
        let page = try await OwnerInboxPage.read(client, status: .open, cursor: cursor, namespace: "needs-you-arrival")
        let rows = page.entries.filter { [.request, .review].contains($0.id.kind) }.map { entry -> NeedsYouWaiting.Row in
            let id = entry.record["request_id"].string ?? entry.id.id
            return (request: .init(project: PageID(entry.id.project ?? ""), id: PageID(id)), blocks: entry.blocking)
        }
        return NeedsYouWaiting(rows, count: page.actionableCount, next: page.next)
    }

    /// The list of the shared page starts with the newest.
    private func sharedPart(_ client: ChecklistClient, from cursor: String?) async throws -> NeedsYouWaiting {
        let query = ["surface": "requests", "owner_inbox_status": "open", "limit": "50", "cursor": cursor].compactMapValues { $0 }
        let list = try await client.read(ProjectionQuery(["v1", "owner", "web", "v1", "workspace"], arguments: query.sorted { $0.key < $1.key }
            .map { URLQueryItem(name: $0.key, value: $0.value) })).decode(WatchValue.self)
        let rows = try list.requireArray("rows").map { row -> NeedsYouWaiting.Row in
            let project = try row.requiredText("project_id"), id = try row.requiredText("id")
            return (request: .init(project: PageID(project), id: PageID(id)), blocks: row["blocking"].bool == true)
        }
        return try NeedsYouWaiting(rows, count: Int(list.requiredText("open_count")) ?? rows.count, next: list["next_cursor"].string)
    }

    private func isOpen(_ target: RequestTarget, _ client: ChecklistClient) async throws -> Bool {
        let path = ["v1", "projects", target.project.rawValue, "requests", target.request.rawValue]
        do {
            let row = try await client.ownerRead(path, project: target.project.rawValue, namespace: "needs-you-arrival")
            let request = row["request"] == .null ? row : row["request"]
            return !["answered", "canceled", "cancelled"].contains(request["state"].string ?? "") && request["owner_snoozed"].bool != true
        } catch let error as ClientError where error.isUnavailableProjection { return false }
    }
}
