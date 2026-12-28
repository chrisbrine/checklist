import ChecklistEvidence
import ChecklistNeedsYou
import ChecklistOwner
import ChecklistSharedNeedsYou
import ChecklistSharedWeb
import ChecklistTransport
import Foundation
import Observation

/// Navigation and pending links belong to the window, including while the page is restarting.
@MainActor @Observable
package final class NeedsYouVisit {
    enum Wish: Equatable { case count, link(RequestTarget?) }

    package let preference: PagePreference
    package internal(set) var open: RequestTarget?
    package internal(set) var notice: String?
    var approval: OwnerInboxTarget?
    private var wish: Wish?
    private(set) var turn = 0
    private(set) var activation = 0
    private var call: NeedsYouCall?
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
        approval = nil
        lead(.filtered(project: project, query: query ?? ""))
    }

    package func followInbox(_ target: OwnerInboxTarget) {
        guard target.isApproval else { return follow(target.requestTarget) }
        (wish, call, notice, approval, turn) = (nil, nil, nil, target, turn + 1)
    }

    /// An alert, a backup link or a note leads to one request. An alert of an older release can lack it.
    package func follow(_ target: RequestTarget?) { want(.link(target)) }

    private func want(_ next: Wish) { (wish, call, notice, approval, turn) = (next, nil, nil, nil, turn + 1) }

    func takeWish() -> Wish? {
        defer { wish = nil }
        return wish
    }

    func takeCall() -> NeedsYouCall? {
        defer { call = nil }
        return call
    }

    private func lead(_ next: NeedsYouCall) {
        call = next
        activation += 1
    }

    /// Revoked projects must not leave a request for Retry to reopen.
    func keep(_ projects: Set<PageID>) {
        if let open, !projects.contains(open.shared.project) {
            self.open = nil
            expected = nil
        }
        switch call {
        case .open(let request), .row(let request):
            if !projects.contains(request.project) { call = nil }
        case .filtered(let project?, _):
            if !projects.contains(PageID(project)) { call = nil }
        default: break
        }
    }

    /// Restore the last request only if a more recent navigation has not superseded it.
    func retry() {
        guard wish == nil else { return }
        if call != nil { activation += 1 }
        else if let open { lead(.open(open.shared)) }
    }

    /// Nothing: the app could not read what is open. Then the window stays as it is and says so.
    func lead(to arrival: NeedsYouArrival?) {
        guard let arrival else { notice = "Checklist could not read what needs you. Try again."; return }
        if case .request(let request) = arrival { return show(request.target) }
        (open, expected) = (nil, nil)
        switch arrival {
        case .row(let request): lead(.row(request))
        case .tickets: lead(.tickets)
        default: lead(.list)
        }
    }

    func show(_ target: RequestTarget) {
        (open, expected) = (target, target.review == nil ? nil : target)
        lead(.open(target.shared))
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
    func arrival(_ client: ChecklistClient, visible: Set<OpaqueID>?) async -> NeedsYouArrival? {
        let sees: (NeedsYouRequest) -> Bool = { visible?.contains($0.target.project) ?? true }
        for _ in 0..<2 {
            do {
                let before = open.flatMap { sees($0.shared) ? $0 : nil }, isKept = if let before { try await isOpen(before, client) } else { false }
                return try await NeedsYouArrival.find(kept: isKept ? before?.shared : nil, sees: sees, tickets: { try await currentOwnerTicketCount(using: client) }) {
                    try await sharedPart(client, from: $0)
                }
            } catch ClientError.refused(_, "CURSOR_RESET") { continue } catch { return nil }
        }
        return nil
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
