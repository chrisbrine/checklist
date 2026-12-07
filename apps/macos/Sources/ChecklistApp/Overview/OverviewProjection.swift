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

    static func read(scope: DashboardScope, text: String, cursor: String?) async -> DashboardRead<Self> {
        await DashboardRead.fetch(cursor: cursor) {
            let query = try query(project: scope.project?.project, text: text, cursor: cursor,
                                  generation: scope.generation)
            let value = try await scope.read(query).decode(WatchValue.self)
            return try Self(value, allowed: scope.allowed, project: scope.project?.project)
        }
    }
}

enum OverviewGroup: String, CaseIterable, Identifiable, Sendable {
    case projectCounts = "project_counts", review = "needs_review", pickup = "needs_pickup", active = "needs_active"
    case quiet = "needs_quiet", recovery = "needs_recovery"
    case recentReviews = "recent_reviews", completion = "completed_since"

    var id: Self { self }

    var title: String {
        switch self {
        case .projectCounts: "Projects"
        case .review: "Ready for review"
        case .pickup: "Ready for pickup"
        case .active: "Active work"
        case .quiet: "Stale checkpoints"
        case .recovery: "Recovery or blocked"
        case .recentReviews: "Latest review results"
        case .completion: "Completed since your last visit"
        }
    }

    static var work: [Self] { [.active, .quiet, .recovery] }

    var emptyMessage: String {
        switch self {
        case .projectCounts: "No projects"
        case .review: "No tickets ready for review"
        case .pickup: "No tickets ready for pickup"
        case .active: "No active work"
        case .quiet: "No stale checkpoints"
        case .recovery: "No tickets blocked or in need of recovery"
        case .recentReviews: "No review results yet"
        case .completion: "Nothing completed since your last visit"
        }
    }

    func read(scope: DashboardScope, since: Date, cursor: String?) async -> DashboardRead<DashboardWorkspacePage> {
        await DashboardRead.fetch(cursor: cursor) {
            var query = DashboardWorkspaceRequest(surface: rawValue, project: scope.project?.project)
            query.cursor = cursor
            query.limit = 50
            if self == .completion { query.since = OverviewDigest.wireTime(since) }
            let value = try await scope.read(query.query(generation: scope.generation)).decode(WatchValue.self)
            return try DashboardWorkspacePage(value, surface: rawValue, allowed: scope.allowed)
        }
    }
}

struct OverviewGroups: Sendable {
    let pages: [OverviewGroup: DashboardWorkspacePage]

    static let empty = Self(pages: [:])

    private init(pages: [OverviewGroup: DashboardWorkspacePage]) { self.pages = pages }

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

    static func read(scope: DashboardScope, since: Date) async -> DashboardRead<Self> {
        await DashboardRead.fetch(cursor: nil) {
            var query = DashboardWorkspaceRequest(surface: "overview", project: scope.project?.project)
            query.since = OverviewDigest.wireTime(since)
            let value = try await scope.read(query.query(generation: scope.generation)).decode(WatchValue.self)
            return try Self(value, allowed: scope.allowed)
        }
    }

    var hasAttention: Bool {
        (OverviewGroup.work + [.review, .pickup]).allSatisfy { pages[$0] != nil }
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
        date.formatted(Date.ISO8601FormatStyle(includingFractionalSeconds: true))
    }
}
