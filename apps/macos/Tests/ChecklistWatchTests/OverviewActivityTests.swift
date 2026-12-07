import ChecklistOwner
@testable import ChecklistOverview
import ChecklistTransport
import ChecklistWatchCore
import XCTest

@MainActor
final class OverviewActivityTests: XCTestCase {
    func testOverviewKeepsVerifiedRequestCountAndProjectScope() throws {
        let value = try overview(count: 8, next: "page-two", requestProject: "p")
        let overview = try OverviewSummary(value, allowed: ["p".opaqueID])
        XCTAssertEqual(overview.requestCount, 8)
        XCTAssertEqual(overview.previous, "previous-page")
        XCTAssertEqual(overview.requests.map(\.id), [WatchID("p", "request")])
        XCTAssertNil(overview.projectCount(WatchID("p", "p"), selection: nil))
        XCTAssertEqual(overview.projectCount(WatchID("p", "p"), selection: WatchID("p", "p")), 7)
        let foreign = try self.overview(count: 8, next: nil, requestProject: "q")
        XCTAssertThrowsError(try OverviewSummary(foreign, allowed: ["p".opaqueID]))
    }

    func testOverviewHasExactCountsWhenTheEntireTicketProjectionIsPresent() throws {
        let complete = try overview(count: 1, next: nil, requestProject: "p", matches: 1)
        let overview = try OverviewSummary(complete, allowed: ["p".opaqueID, "q".opaqueID])
        XCTAssertEqual(overview.projectCount(WatchID("p", "p"), selection: nil), 1)
        XCTAssertEqual(overview.projectCount(WatchID("q", "q"), selection: nil), 0)
    }

    func testOverviewSearchUsesScopedSummaryQueryAndCursor() throws {
        let query = try OverviewSummary.query(project: "p", text: " Release notes ", cursor: "next-page",
                                              generation: "4")
        XCTAssertEqual(query.path, ["v1", "projects", "p", "tickets"])
        XCTAssertEqual(query.projectID, "p")
        XCTAssertEqual(query.scopeGeneration, "4")
        let arguments = Dictionary(uniqueKeysWithValues: query.arguments.compactMap { item in
            item.value.map { (item.name, $0) }
        })
        XCTAssertEqual(arguments["text"], "Release notes")
        XCTAssertEqual(arguments["cursor"], "next-page")
        XCTAssertEqual(WatchFixture.view(arguments)["surface"], "overview")
    }

    func testOverviewRequestDetailAcceptsOnlyTheExactScopedSelection() throws {
        let payload = try Self.decode(["request": ["id": "request", "project_id": "p",
                                                    "title": "Answer", "spec": ["explanation": "Confirm the plan"]]])
        let detail = try OverviewRequestDetail(payload, matching: WatchID("p", "request"))
        XCTAssertEqual(detail.title, "Answer")
        XCTAssertEqual(detail.instructions, "Confirm the plan")
        XCTAssertThrowsError(try OverviewRequestDetail(payload, matching: WatchID("q", "request")))
    }

    func testActivityWorkspaceProjectionKeepsTotalAndOpaqueCursors() throws {
        let query = ActivityProjection.workspace(project: "p", text: " note ", cursor: "next+/==", generation: "4")
        XCTAssertEqual(query.path, ["v1", "workspace"])
        XCTAssertEqual(query.projectID, "p")
        XCTAssertFalse(query.reusable)
        let arguments = Dictionary(uniqueKeysWithValues: query.arguments.map { ($0.name, $0.value) })
        XCTAssertEqual(arguments["cursor"], "next+/==")
        XCTAssertEqual(arguments["text"], "note")
        let wire = try Self.decode(Self.activityPage(project: "p"))
        let page = try ActivityPage(workspace: wire, allowed: ["p".opaqueID])
        XCTAssertEqual(page.total, 48)
        XCTAssertEqual(page.next, "older")
        XCTAssertEqual(page.previous, "newer")
        XCTAssertEqual(page.visibleEvents(matching: "ignored").count, 1)
        XCTAssertThrowsError(try ActivityPage(workspace: wire, allowed: ["q".opaqueID]))
    }

    func testActivityFallsBackToRawProjectHistoryOnlyForUnsupportedSurface() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets": reply.json(WatchFixture.page(tasks: []))
            case "/v1/workspace": reply.json(400, ["error": ["code": "INVALID_INPUT"]])
            case "/v1/projects/p/history": reply.json(Self.historyPage(project: "p"))
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let stream = try await fixture.start(model)
        defer { stream.cancel() }
        let scope = try XCTUnwrap(DashboardScope(watcher: model, project: WatchID("p", "p"), windowID: UUID()))
        let result = await ActivityResponse.read(scope: scope, text: "archive", token: nil, history: false)
        guard case .loaded(let page) = result else { return XCTFail("Expected project history") }
        XCTAssertTrue(page.recordHistoryOnly)
        XCTAssertNil(page.total)
        XCTAssertNil(page.next)
        XCTAssertEqual(page.visibleEvents(matching: "archive").map(\.id), [WatchID("p", "event")])
        XCTAssertTrue(page.visibleEvents(matching: "review").isEmpty)
        let request = try XCTUnwrap(fixture.server.requests.first { $0.path.hasSuffix("/history") })
        XCTAssertEqual(WatchFixture.args(request), ["entity": "project", "limit": "50"])
    }

    func testActivityDoesNotFallbackOnRevocationOrCrossProjectHistory() throws {
        XCTAssertFalse(DashboardWorkspaceRequest.lacksSurface(ClientError.refused(status: 403, code: "SCOPE_DENIED")))
        let value = try Self.decode(Self.historyPage(project: "p"))
        XCTAssertThrowsError(try ActivityPage(history: value, project: "q"))
        XCTAssertFalse(DashboardWorkspaceRequest.lacksSurface(ClientError.refused(status: 409, code: "CURSOR_RESET")))
    }

    func testDashboardScopeFencesArchivedAndRevokedProjects() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets": reply.json(WatchFixture.page(tasks: []))
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let stream = try await fixture.start(model)
        defer { stream.cancel() }

        let window = UUID()
        let archived = WatchID("old", "old")
        let global = try XCTUnwrap(DashboardScope(watcher: model, project: nil, windowID: window))
        XCTAssertEqual(global.allowed, ["p".opaqueID, "q".opaqueID])
        XCTAssertNil(DashboardScope(watcher: model, project: archived, windowID: window))
        let activity = try XCTUnwrap(DashboardScope(watcher: model, project: archived, windowID: window,
                                                    allowArchived: true))
        XCTAssertEqual(activity.allowed, ["old".opaqueID])

        model.connectionStatus(.revoked)
        XCTAssertNil(DashboardScope(watcher: model, project: archived, windowID: window, allowArchived: true))
        XCTAssertNil(DashboardScope(watcher: model, project: nil, windowID: window))
    }

    func testOverviewDigestSeparatesProjectAndInstallationAndClampsClockRollback() throws {
        let a = try digestKey(incarnation: "a", project: "p")
        XCTAssertNotEqual(a, try digestKey(incarnation: "b", project: "p"))
        XCTAssertNotEqual(a, try digestKey(incarnation: "a", project: "q"))
        XCTAssertNotEqual(a, try digestKey(incarnation: "a", project: nil))
        let now = Date(timeIntervalSince1970: 100_000)
        XCTAssertEqual(OverviewDigest.baseline(now.addingTimeInterval(20), now: now), now)
        XCTAssertEqual(OverviewDigest.baseline(nil, now: now), now.addingTimeInterval(-86_400))
    }
}

private extension OverviewActivityTests {
    func overview(count: Int, next: String?, requestProject: String, matches: Int = 7) throws -> WatchValue {
        try Self.decode([
            "schema_version": 1,
            "tickets_page": [
                "tasks": [WatchFixture.record("ticket", "p", "queued")],
                "matched_count": matches, "scoped_count": 9, "has_more": next != nil,
                "next_cursor": next as Any? ?? NSNull(), "previous_cursor": "previous-page",
                "overview_request_count": count,
                "overview_requests": [["id": "request", "project_id": requestProject, "title": "Check plan"]],
            ],
        ])
    }

    func digestKey(incarnation: String, project: String?) throws -> String {
        let scope = try Self.decode([
            "origin": "https://localhost",
            "serverID": "server", "incarnation": incarnation, "authorityEpoch": "1", "issuer": "owner",
            "issuerGeneration": "4",
        ], as: InstallationScope.self)
        return try OverviewDigest.key(scope: scope, project: project)
    }

    nonisolated static func decode<T: Decodable>(_ values: [String: Any], as type: T.Type) throws -> T {
        try JSONDecoder().decode(type, from: JSONSerialization.data(withJSONObject: values))
    }

    nonisolated static func decode(_ values: [String: Any]) throws -> WatchValue {
        try decode(values, as: WatchValue.self)
    }

    nonisolated static func activityPage(project: String) -> [String: Any] {
        ["workspace_version": 1, "surface": "activity", "total": 48, "has_more": true, "next_cursor": "older",
         "previous_cursor": "newer", "rows": [["id": "event", "project_id": project, "kind": "note_sent"]]]
    }

    nonisolated static func historyPage(project: String) -> [String: Any] {
        ["events": [["id": "event", "kind": "project_archived", "subject": ["id": project]]],
         "messages": [], "has_more": false, "next_cursor": "latest"]
    }
}
