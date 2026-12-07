import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import CryptoKit
import Foundation

package struct OverviewSummary: Sendable {
    package let requestCount: Int64
    package let requests: [WatchRow]
    package let tickets: WatchTicketPage
    package let previous: String?

    package init(_ value: WatchValue, allowed: Set<OpaqueID>, project: String? = nil) throws {
        let page = value["tickets_page"]
        guard let count = page["overview_request_count"].integer, count >= 0,
              case .array(let rawRequests) = page["overview_requests"], rawRequests.count <= 3,
              count >= rawRequests.count, case .array(let rawTickets) = page["tasks"] else {
            throw ClientError.invalidResponse
        }
        let visible = project.map { allowed.intersection([$0.opaqueID]) } ?? allowed
        requests = try DashboardWorkspacePage.scopedRows(rawRequests, allowed: visible)
        _ = try DashboardWorkspacePage.scopedRows(rawTickets, allowed: visible)
        tickets = try WatchTicketPage(value, project: project, excluding: [])
        requestCount = count
        previous = page["previous_cursor"].string
    }

    package static func query(project: String?, text: String, cursor: String? = nil,
                              generation: String? = nil) throws -> ProjectionQuery {
        var query = WatchQuery(project: project)
        query.text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return try query.request(cursor: cursor, generation: generation, surfaceOverride: "overview")
    }

    package func projectCount(_ project: WatchID, selection: WatchID?) -> Int64? {
        if let selection { return project == selection ? tickets.matched : nil }
        guard tickets.next == nil, tickets.matched == tickets.tasks.count else { return nil }
        return Int64(tickets.tasks.filter { $0.id.project.opaqueID == project.project.opaqueID }.count)
    }
}

enum OverviewGroup: String, CaseIterable, Identifiable, Sendable {
    case review = "needs_review", pickup = "needs_pickup", active = "needs_active"
    case quiet = "needs_quiet", recovery = "needs_recovery", today = "needs_done_today"
    case recentReviews = "recent_reviews", completion = "completed_since"

    var id: Self { self }

    var title: String {
        switch self {
        case .review: "Ready for review"
        case .pickup: "Ready for pickup"
        case .active: "Active work"
        case .quiet: "Stale checkpoints"
        case .recovery: "Recovery or blocked"
        case .today: "Done today"
        case .recentReviews: "Latest review results"
        case .completion: "Completed since your last visit"
        }
    }

    static var work: [Self] { [.active, .quiet, .recovery] }
}

struct OverviewGroups: Sendable {
    let pages: [OverviewGroup: DashboardWorkspacePage]

    init(_ value: WatchValue, allowed: Set<OpaqueID>) throws {
        guard value["workspace_version"].integer == 1, value["surface"].string == "overview",
              case .object(let groups) = value["groups"] else { throw ClientError.invalidResponse }
        var pages: [OverviewGroup: DashboardWorkspacePage] = [:]
        for group in OverviewGroup.allCases {
            guard let page = groups[group.rawValue] else { continue }
            pages[group] = try DashboardWorkspacePage(page, surface: group.rawValue, allowed: allowed)
        }
        self.pages = pages
    }
}

package enum OverviewDigest {
    package static func key(scope: InstallationScope, project: String?) throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let scopeKey = try encoder.encode(scope)
        let identity = scopeKey + Data([0]) + Data((project ?? "").utf8)
        return "checklist.overview.lastVisit." + SHA256.hash(data: identity).map { String(format: "%02x", $0) }.joined()
    }

    package static func baseline(_ saved: Date?, now: Date) -> Date {
        min(saved ?? now.addingTimeInterval(-86_400), now)
    }

    static func wireTime(_ date: Date) -> String {
        date.formatted(.iso8601)
    }
}
