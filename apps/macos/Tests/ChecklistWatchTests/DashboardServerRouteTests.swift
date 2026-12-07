import ChecklistOwner
@testable import ChecklistOverview
import ChecklistTransport
import ChecklistWatchCore
import XCTest

@MainActor
final class DashboardServerRouteTests: XCTestCase {
    func testOverviewProjectCountsUseExactTotalsAndPageBothWays() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            guard request.path == "/v1/workspace" else { return Self.bootstrap(request, reply) }
            let args = WatchFixture.args(request)
            switch args["surface"] {
            case "overview":
                reply.json(Self.overview(["project_counts": Self.page("project_counts", rows: [
                    Self.projectCount("p", count: 127),
                ], total: 2, next: "preview-next")]))
            case "project_counts":
                reply.json(["data": Self.page("project_counts", rows: [Self.projectCount("q", count: 0)],
                                              total: 2, previous: "before")])
            default: return false
            }
            return true
        }
        let scope = try await start(fixture, project: nil)
        let result = await OverviewGroups.read(scope: scope, since: .now)
        guard case .loaded(let groups) = result else { return XCTFail("Expected Overview groups") }
        let counts = try XCTUnwrap(groups.pages[.projectCounts])
        XCTAssertEqual(counts.total, 2)
        XCTAssertEqual(counts.rows.first?.value["ticket_count"].integer, 127)
        XCTAssertEqual(counts.next, "preview-next")
        let focused = await OverviewGroup.projectCounts.read(scope: scope, since: .now, cursor: "after")
        guard case .loaded(let page) = focused else { return XCTFail("Expected project count page") }
        XCTAssertEqual(page.rows.first?.id, WatchID("q", "q"))
        XCTAssertEqual(page.rows.first?.value["ticket_count"].integer, 0)
        XCTAssertEqual(page.previous, "before")
        XCTAssertNil(page.next)
        XCTAssertEqual(Self.workspaceArguments(fixture).last,
                       ["surface": "project_counts", "limit": "50", "cursor": "after"])
    }

    func testOverviewAttentionCombinesScopedRequestsPickupAndReview() async throws {
        let fixture = try Self.scopedFixture { args, reply in
            let scope = args["project_id"] ?? ""
            var groups = [String: [String: Any]]()
            for surface in ["needs_active", "needs_quiet", "needs_recovery"] {
                groups[surface] = Self.page(surface, rows: [], total: 0)
            }
            groups["needs_pickup"] = Self.page("needs_pickup", rows: [Self.row("waiting", project: scope)], total: 17)
            groups["needs_review"] = Self.page("needs_review", rows: [Self.row("review", project: scope)], total: 1)
            reply.json(Self.overview(groups))
        }
        let scope = try await start(fixture)
        let insights = await OverviewGroups.read(scope: scope, since: .now)
        let result = await OverviewSummary.read(scope: scope, text: " release plan ", cursor: "earlier-page")
        guard case .loaded(let groups) = insights, case .loaded(let summary) = result else {
            return XCTFail("Expected scoped Overview attention")
        }
        XCTAssertTrue(groups.hasAttention)
        XCTAssertEqual(groups.pages[.pickup]?.total, 17)
        XCTAssertEqual(groups.pages[.review]?.rows.first?.id, WatchID("p", "review"))
        XCTAssertEqual(summary.requestCount, 8)
        XCTAssertEqual(summary.requests.first?.id, WatchID("p", "request"))
        let request = try XCTUnwrap(fixture.server.requests.first { $0.path == "/v1/projects/p/tickets" })
        let args = WatchFixture.args(request)
        XCTAssertEqual(WatchFixture.view(args)["surface"], "overview")
        XCTAssertEqual(args["text"], "release plan")
        XCTAssertEqual(args["cursor"], "earlier-page")
    }

    func testOverviewWorkAttentionKeepsExactAttemptsAndWaitsInFocusedPages() async throws {
        let fixture = try Self.scopedFixture { args, reply in
            let surface = args["surface"] ?? ""
            let work = ["attempt_id": surface, "session_state": "active", "waiting_for_resource": "feedback"]
            var row = Self.row("work", project: args["project_id"] ?? "")
            row["active_work"] = work
            reply.json(["data": Self.page(surface, rows: [row], total: 1)])
        }
        let scope = try await start(fixture)
        for group in OverviewGroup.work {
            let result = await group.read(scope: scope, since: .now, cursor: "older")
            guard case .loaded(let page) = result else { return XCTFail("Expected \(group.rawValue)") }
            let work = page.rows.first?.value["active_work"]
            XCTAssertEqual(work?["attempt_id"].string, group.rawValue)
            XCTAssertEqual(work?["waiting_for_resource"].string, "feedback")
        }
        XCTAssertEqual(Self.workspaceArguments(fixture).compactMap { $0["surface"] }, OverviewGroup.work.map(\.rawValue))
        XCTAssertTrue(Self.workspaceArguments(fixture).allSatisfy { $0["project_id"] == "p" && $0["since"] == nil })
    }

    func testOverviewReviewCardsUseVerdictIdentityAndReadMoreProjects() async throws {
        let fixture = try Self.scopedFixture { args, reply in
            let rows = [Self.review("newer", verdict: "pass"), Self.review("older", verdict: "reject")]
            let next = args["cursor"] == nil ? "start-more" : nil
            reply.json(["data": Self.page("recent_reviews", rows: rows, total: 8, next: next,
                                          previous: next == nil ? "start" : nil)])
        }
        let scope = try await start(fixture, project: nil)
        let result = await OverviewGroup.recentReviews.read(scope: scope, since: .now, cursor: "start-more")
        guard case .loaded(let page) = result else { return XCTFail("Expected verdicts") }
        XCTAssertEqual(page.total, 8)
        XCTAssertEqual(page.rows.map(\.id.id), ["newer", "older"])
        XCTAssertEqual(page.rows.map { $0.value["task_id"].string }, ["ticket", "ticket"])
        XCTAssertEqual(page.rows.map { $0.value["verdict"].string }, ["pass", "reject"])
        XCTAssertEqual(page.previous, "start")
    }

    func testOverviewCompletionUsesOneCutoffAcrossPagesAndNewCutoffAfterClear() async throws {
        let fixture = try Self.scopedFixture { args, reply in
            let next = args["cursor"] == nil ? "completed-next" : nil
            var row = Self.row("done", project: args["project_id"] ?? "")
            row["completed_at"] = "2026-12-07T15:00:00.123Z"
            reply.json(["data": Self.page("completed_since", rows: [row], total: 9, next: next)])
        }
        let scope = try await start(fixture)
        let since = Date(timeIntervalSince1970: 1_796_640_000.125)
        let initial = await OverviewGroup.completion.read(scope: scope, since: since, cursor: nil)
        guard case .loaded(let firstPage) = initial else { return XCTFail("Expected completed tickets") }
        let continuation = await OverviewGroup.completion.read(scope: scope, since: since, cursor: firstPage.next)
        guard case .loaded(let nextPage) = continuation else { return XCTFail("Expected same digest") }
        let clear = since.addingTimeInterval(20)
        _ = await OverviewGroup.completion.read(scope: scope, since: clear, cursor: nil)
        XCTAssertEqual(nextPage.total, 9)
        XCTAssertEqual(nextPage.rows.first?.value["completed_at"].string, "2026-12-07T15:00:00.123Z")
        let requests = Self.workspaceArguments(fixture)
        XCTAssertEqual(requests.map { $0["cursor"] }, [nil, "completed-next", nil])
        XCTAssertEqual(requests.compactMap { $0["since"] },
                       [OverviewDigest.wireTime(since), OverviewDigest.wireTime(since), OverviewDigest.wireTime(clear)])
        XCTAssertTrue(OverviewDigest.wireTime(since).hasSuffix(".125Z"))
    }

    func testActivityFindUsesScopedServerMatchingAndExactBidirectionalCursors() async throws {
        let fixture = try Self.scopedFixture { args, reply in
            var row = Self.row("event", project: args["project_id"] ?? "")
            row["kind"] = "note_sent"
            row["data"] = ["reason": "Approval requested"]
            reply.json(["data": Self.page("activity", rows: [row], total: 56, next: "older+/==", previous: "newer")])
        }
        let scope = try await start(fixture, project: WatchID("old", "old"), allowArchived: true)
        let response = await ActivityResponse.read(scope: scope, text: " approval ", token: "current", history: false)
        guard case .loaded(let page) = response else { return XCTFail("Expected Activity page") }
        XCTAssertEqual(page.visibleEvents(matching: "approval").first?.id, WatchID("old", "event"))
        XCTAssertEqual(page.total, 56)
        XCTAssertEqual(page.next, "older+/==")
        XCTAssertEqual(page.previous, "newer")
        XCTAssertEqual(Self.workspaceArguments(fixture).last,
                       ["surface": "activity", "project_id": "old", "text": "approval", "limit": "50", "cursor": "current"])
    }

    func testDashboardRoutesHandleMissingForbiddenAndResetWithoutFallingBack() async throws {
        let modes = Record<DashboardFailure>()
        let fixture = try WatchFixture { request, reply, _ in
            if ["/v1/workspace", "/v1/projects/p/tickets"].contains(request.path), let mode = modes.values.last {
                reply.json(mode.status, ["error": ["code": mode.rawValue]])
                return true
            }
            return Self.bootstrap(request, reply)
        }
        let scope = try await start(fixture)
        for mode in DashboardFailure.allCases where mode != .forbidden {
            modes.add(mode)
            await verifyFailure(mode, scope: scope)
        }
        modes.add(.forbidden)
        let refused = await ActivityResponse.read(scope: scope, text: "Find", token: nil, history: false)
        guard case .failed(.denied) = refused else { return XCTFail("Expected a real 403 to fail as denied") }
        XCTAssertFalse(fixture.server.requests.contains { $0.path.hasSuffix("/history") })
        XCTAssertEqual(Self.workspaceArguments(fixture).count, (DashboardFailure.allCases.count - 1) * 10 + 1)
    }

    func testActivityCancelsDelayedResultsAfterFindChanges() async throws {
        let pending = Record<LoopbackHTTPS.Reply>()
        let fixture = try Self.scopedFixture { args, reply in
            if args["text"] == "old" { pending.add(reply) }
            else { reply.json(["data": Self.page("activity", rows: [Self.row("new", project: "p")], total: 1)]) }
        }
        let scope = try await start(fixture)
        let old = Task { await ActivityResponse.read(scope: scope, text: "old", token: nil, history: false) }
        defer { old.cancel() }
        try await waitForWatch { pending.values.count == 1 }
        old.cancel()
        let current = await ActivityResponse.read(scope: scope, text: "new", token: nil, history: false)
        pending.values.first?.json(["data": Self.page("activity", rows: [Self.row("old", project: "p")], total: 1)])
        guard case .loaded(let page) = current else { return XCTFail("Expected current search") }
        guard case .failed(.stale) = await old.value else { return XCTFail("Canceled search published a result") }
        XCTAssertEqual(page.events.first?.id, WatchID("p", "new"))
    }
}

private extension DashboardServerRouteTests {
    enum DashboardFailure: String, CaseIterable, Sendable {
        case absent = "NOT_FOUND"
        case unavailable = "NOT_IMPLEMENTED"
        case denied = "SCOPE_DENIED"
        case reset = "CURSOR_RESET"
        case forbidden = "FORBIDDEN"

        var status: Int {
            switch self {
            case .absent, .denied: 404
            case .unavailable: 501
            case .reset: 409
            case .forbidden: 403
            }
        }

        func matches<T: Sendable>(_ result: DashboardRead<T>, continuation: Bool = true) -> Bool {
            switch (self, result) {
            case (.absent, .empty), (.unavailable, .empty), (.denied, .failed(.denied)): true
            case (.reset, .reset): continuation
            case (.reset, .failed(.stale)): !continuation
            default: false
            }
        }

        func matches(_ result: ActivityResponse) -> Bool {
            switch (self, result) {
            case (.absent, .empty), (.unavailable, .empty), (.denied, .failed(.denied)), (.reset, .reset): true
            default: false
            }
        }
    }

    func verifyFailure(_ mode: DashboardFailure, scope: DashboardScope) async {
        let overview = await OverviewGroups.read(scope: scope, since: .now)
        XCTAssertTrue(mode.matches(overview, continuation: false), "Overview \(mode)")
        for group in OverviewGroup.allCases {
            let page = await group.read(scope: scope, since: .now, cursor: "cursor")
            XCTAssertTrue(mode.matches(page), "\(group.rawValue) \(mode)")
        }
        let summary = await OverviewSummary.read(scope: scope, text: "Find", cursor: "cursor")
        XCTAssertTrue(mode.matches(summary), "Overview Find \(mode)")
        let activity = await ActivityResponse.read(scope: scope, text: "Find", token: "cursor", history: false)
        XCTAssertTrue(mode.matches(activity), "Activity \(mode)")
    }

    nonisolated static func bootstrap(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        switch request.path {
        case "/v1/projects": WatchFixture.projects(reply)
        case "/v1/tickets": reply.json(WatchFixture.page(tasks: []))
        default: return false
        }
        return true
    }

    func start(_ fixture: WatchFixture, project: WatchID? = WatchID("p", "p"),
               allowArchived: Bool = false) async throws -> DashboardScope {
        addTeardownBlock { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        addTeardownBlock { watch.cancel() }
        return try XCTUnwrap(DashboardScope(watcher: model, project: project, windowID: UUID(),
                                            allowArchived: allowArchived))
    }

    nonisolated static func scopedFixture(
        workspace: @escaping @Sendable ([String: String], LoopbackHTTPS.Reply) -> Void
    ) throws -> WatchFixture {
        try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/workspace": workspace(WatchFixture.args(request), reply)
            case "/v1/projects/p/tickets": reply.json(ticketSummary)
            default: return bootstrap(request, reply)
            }
            return true
        }
    }

    nonisolated static var ticketSummary: [String: Any] {
        let ticket = WatchFixture.record("ticket", "p", "queued")
        let request = ["id": "request", "project_id": "p", "title": "Confirm release"]
        return ["data": ["schema_version": 1, "tickets_page": [
            "matched_count": 1, "scoped_count": 1, "tasks": [ticket], "has_more": false,
            "overview_request_count": 8, "overview_requests": [request], "previous_cursor": "more-recent",
        ]]]
    }

    nonisolated static func overview(_ groups: [String: [String: Any]]) -> [String: Any] {
        ["data": ["workspace_version": 1, "surface": "overview", "groups": groups]]
    }

    nonisolated static func page(_ surface: String, rows: [[String: Any]], total: Int,
                                 next: String? = nil, previous: String? = nil) -> [String: Any] {
        ["workspace_version": 1, "surface": surface, "rows": rows, "total": total, "has_more": next != nil,
         "next_cursor": next as Any? ?? NSNull(), "previous_cursor": previous as Any? ?? NSNull()]
    }

    nonisolated static func row(_ id: String, project: String) -> [String: Any] {
        ["id": id, "project_id": project]
    }

    nonisolated static func projectCount(_ project: String, count: Int) -> [String: Any] {
        ["id": project, "project_id": project, "ticket_count": count]
    }

    nonisolated static func review(_ id: String, verdict: String) -> [String: Any] {
        ["id": id, "project_id": "p", "task_id": "ticket", "task_title": "Release",
         "verdict": verdict, "actor": "Independent reviewer", "created_at": "2026-12-07T14:00:00Z"]
    }

    static func workspaceArguments(_ fixture: WatchFixture) -> [[String: String]] {
        fixture.server.requests.filter { $0.path == "/v1/workspace" }.map(WatchFixture.args)
    }
}
