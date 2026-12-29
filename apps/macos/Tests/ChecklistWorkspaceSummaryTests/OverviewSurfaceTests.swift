@testable import ChecklistSharedWeb
import ChecklistWorkspaceSummary
import Foundation
import XCTest

@MainActor
final class OverviewSurfaceTests: XCTestCase {
    private let alpha = PageProject(id: "alpha", name: "Alpha")
    private let beta = PageProject(id: "beta", name: "Beta")
    private let suite = "Checklist.SummaryTests." + UUID().uuidString
    private let desk = SpySummaryDesk()
    private var now = Date(timeIntervalSince1970: 1_798_300_000)
    private var defaults: UserDefaults { UserDefaults(suiteName: suite)! }
    private var saved: Date? { defaults.object(forKey: "installation.owner.all") as? Date }
    private let overview = "/v1/workspace/overview?surface=overview&since="

    private func window(_ projects: [PageProject]? = nil) async -> SummaryReadHarness {
        let surface = OverviewSurface(projects: projects ?? [alpha, beta], desk: desk, defaults: defaults) { [unowned self] in now }
        await surface.prepare()
        return SummaryReadHarness(surface: surface)
    }

    private func row(_ id: String) -> String {
        #"{"project_id":"alpha","id":"\#(id)","key":"A-1","title":"Task","revision":"3","status_id":"s1","category":"done","status_name":"Done","readiness":"ready"}"#
    }

    private func payload(_ ids: [String], active: [String] = [], reviews: [String] = []) -> String {
        """
        {"schema_version":1,"workspace_version":1,"surface":"overview","groups":{
          "project_counts":{"rows":[{"id":"alpha","project_id":"alpha","ticket_count":"7"}],"total":"1","has_more":false},
          "needs_active":{"rows":[\(active.map(row).joined(separator: ","))],"total":"\(active.count)","has_more":false},
          "recent_reviews":{"rows":[\(reviews.joined(separator: ","))],"total":"\(reviews.count)","has_more":false},
          "completed_since":{"rows":[\(ids.map(row).joined(separator: ","))],"total":"\(ids.count)","has_more":false}
        }}
        """
    }

    private func since(_ visit: [String: String]) throws -> String {
        let time = try XCTUnwrap(visit["since"])
        XCTAssertTrue(SummaryReads.validISOInstant(time))
        return time
    }

    private func handle(_ visit: [String: String]) throws -> [String: String] {
        let token = try XCTUnwrap(visit["visit"])
        XCTAssertNotNil(token.wholeMatch(of: /[A-Za-z0-9_-]{1,128}/))
        return ["visit": token]
    }

    func testTwoWindowsReopenAfterAdvanceAndClearWithMonotonicNativePreference() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        let first = await window(), second = await window()
        let start = try await first.ask("begin_digest"), initial = try since(start)
        XCTAssertEqual(start["first"], "true")
        XCTAssertEqual(saved, now.addingTimeInterval(-86_400))
        now.addTimeInterval(300)
        let newer = try await second.ask("begin_digest")
        XCTAssertEqual(try since(newer), initial)
        try await second.deliver(payload(["a"]), path: overview + initial)
        let entry = now
        now.addTimeInterval(30)
        let result = try await second.ask("advance_digest", handle(newer))
        XCTAssertTrue(result.isEmpty)
        XCTAssertEqual(saved, entry)
        try await first.deliver(payload([]), path: overview + initial)
        try await first.ask("advance_digest", handle(start))
        XCTAssertEqual(saved, entry)
        first.surface.end()
        let reopened = await window()
        let later = try await reopened.ask("begin_digest")
        XCTAssertEqual(later["first"], "false")
        XCTAssertEqual(SummaryReads.parseISOInstant(try since(later)), entry)
        try await second.deliver(payload(["a"]), path: overview + initial)
        await second.refuse("advance_digest", try handle(newer))
        let cleared = try await second.ask("clear_digest", handle(newer))
        XCTAssertNotEqual(cleared["visit"], newer["visit"])
        XCTAssertEqual(cleared["first"], "false")
        XCTAssertEqual(saved, now)
        await second.refuse("clear_digest", try handle(newer))
        second.surface.end()
        let third = await window()
        let afterClear = try await third.ask("begin_digest")
        XCTAssertEqual(try since(afterClear), try since(cleared))
        let future = now
        now.addTimeInterval(-300)
        let rollback = try await third.ask("begin_digest")
        XCTAssertEqual(SummaryReads.parseISOInstant(try since(rollback)), now)
        try await third.deliver(payload([]), path: overview + since(rollback))
        try await third.ask("advance_digest", handle(rollback))
        XCTAssertEqual(saved, future)
    }

    func testClippedFourthRowSurvivesADayAndShadowedOrEmptyDigestCannotClear() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        let h = await window()
        let visit = try await h.ask("begin_digest"), fields = try handle(visit), path = try overview + since(visit)
        try await h.deliver(payload(["a", "b", "c", "d"]), path: path)
        await h.refuse("advance_digest", fields)
        await h.refuse("clear_digest", fields)
        await h.refuse("open_ticket", ["project_id": "alpha", "task_id": "d"])
        h.surface.end()
        now.addTimeInterval(90_000)
        let next = await window()
        let again = try await next.ask("begin_digest")
        XCTAssertEqual(try since(again), try since(visit))
        XCTAssertEqual(again["first"], "false")
        try await next.deliver(payload(["a"], active: ["a"]), path: path)
        await next.refuse("advance_digest", try handle(again))
        await next.refuse("clear_digest", try handle(again))
        try await next.deliver(payload([]), path: path)
        await next.refuse("clear_digest", try handle(again))
    }

    func testFocusedPagesRequireMaskedConsecutiveUniqueChainAndTrustedClear() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        let h = await window()
        let visit = try await h.ask("begin_digest"), fields = try handle(visit)
        let path = try "/v1/workspace/overview?surface=completed_since&limit=50&since=" + since(visit)
        let rows = (1...50).map { row("row-\($0)") }.joined(separator: ",")
        let first = #"{"schema_version":1,"workspace_version":1,"surface":"completed_since","rows":[\#(rows)],"total":"51","has_more":true,"next_cursor":"raw-p2"}"#
        let last = #"{"schema_version":1,"workspace_version":1,"surface":"completed_since","rows":[\#(row("last"))],"total":"51","has_more":false,"previous_cursor":"raw-p1"}"#
        let reply = try await h.deliver(first, path: path)
        let cursor = try XCTUnwrap(reply["next_cursor"] as? String)
        XCTAssertNotEqual(cursor, "raw-p2")
        await h.refuse("clear_digest", fields)
        let page = path + "&cursor=" + cursor
        try await h.deliver(last.replacingOccurrences(of: "last", with: "row-1"), path: page)
        await h.refuse("clear_digest", fields)
        try await h.deliver(first.replacingOccurrences(of: "raw-p2", with: "new-chain"), path: path)
        try await h.deliver(last, path: page)
        await h.refuse("clear_digest", fields)
        try await h.deliver(first, path: path)
        try await h.deliver(last.replacingOccurrences(of: "51", with: "52"), path: page)
        await h.refuse("clear_digest", fields)
        try await h.deliver(last, path: page)
        await h.refuse("clear_digest", fields)
        try await h.deliver(first, path: path)
        try await h.deliver(last, path: page)
        h.surface.changed()
        await h.refuse("clear_digest", fields)
        do { try await h.deliver("{}", path: page); XCTFail("Invalid page") } catch {}
        await h.refuse("clear_digest", fields)
        try await h.deliver(last, path: page)
        await h.refuse("advance_digest", fields)
        XCTAssertEqual(h.surface.requests["clear_digest"]?.press, true)
        XCTAssertEqual(saved, now.addingTimeInterval(-86_400))
        await h.refuse("clear_digest", fields.merging(["since": "2026-12-26T15:00:00Z"]) { $1 })
        await h.refuse("clear_digest", fields.merging(["project_id": "alpha"]) { $1 })
        desk.allowProject = false
        await h.refuse("clear_digest", fields)
        desk.allowProject = true
        try await h.ask("clear_digest", fields)
        XCTAssertEqual(saved, now)
        await h.refuse("clear_digest", fields)
    }

    func testProjectChangesOldViewLateReadsAndRevocationDuringSave() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        let h = await window()
        let all = try await h.ask("begin_digest"), originalPath = try overview + since(all)
        let route = try NativeProjection.route(originalPath, in: h.surface.routes), old = PageAddress(originalPath, route: route)
        XCTAssertTrue(h.surface.accepts(old))
        let scoped = try await h.ask("begin_digest", ["project_id": "alpha"])
        let path = try overview + since(scoped) + "&project_id=" + alpha.selector
        try await h.deliver(payload(["a"]), path: path)
        await h.refuse("advance_digest", try handle(all))
        await h.refuse("advance_digest", try handle(scoped))
        let fields = try handle(scoped).merging(["project_id": "alpha"]) { $1 }
        try await h.ask("advance_digest", fields)
        XCTAssertEqual(defaults.object(forKey: "installation.owner.alpha") as? Date, now)
        XCTAssertEqual(saved, now.addingTimeInterval(-86_400))
        let back = try await h.ask("begin_digest")
        XCTAssertEqual(try since(back), try since(all))
        let stale = try SummaryReadHarness.projectedValue(payload(["a"]), fields: h.surface.replyFields, projects: [alpha])
        XCTAssertTrue(h.surface.accepts(PageAddress(originalPath, route: route)))
        XCTAssertThrowsError(try h.surface.delivered(stale, for: old))
        await h.refuse("advance_digest", try handle(back))
        try await h.deliver(payload(["a"]), path: originalPath)
        let other = SummaryReadHarness(surface: h.surface)
        await other.refuse("clear_digest", try handle(back))
        desk.identity = "different-owner"
        await h.refuse("advance_digest", try handle(back))
        desk.identity = "installation.owner"
        desk.beforeValidate = { [weak surface = h.surface, beta] in surface?.scope(to: [beta]) }
        await h.refuse("clear_digest", try handle(back))
        XCTAssertEqual(saved, now.addingTimeInterval(-86_400))
        XCTAssertEqual(desk.kept, [PageID("beta")])
    }
}

extension OverviewSurfaceTests {
    func testAccessibleClearReturnsReplacementOnlyOnCurrentNativeConfirmation() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        let h = await window(), baseline = now.addingTimeInterval(-86_400)
        let visit = try await h.ask("begin_digest"), fields = try handle(visit), path = try overview + since(visit)
        let renamed = [PageProject(id: "alpha", name: "Renamed"), beta]
        @MainActor func offer(_ confirm: Bool) async -> [String: String]? {
            await withCheckedContinuation { reply in
                desk.confirmClear = nil
                h.surface.offer(h.makeRequest("clear_digest", fields)) { reply.resume(returning: $0) }
                XCTAssertEqual(saved, baseline)
                desk.confirmClear?(confirm)
            }
        }
        try await h.deliver(payload(["a", "b", "c", "d"]), path: path)
        let clipped = await offer(true)
        XCTAssertNil(clipped)
        XCTAssertNil(desk.confirmClear)
        try await h.deliver(payload(["a"]), path: path)
        let cancelled = await offer(false)
        XCTAssertNil(cancelled)
        desk.beforeValidate = { [weak surface = h.surface] in surface?.scope(to: renamed) }
        let obsolete = await offer(true)
        XCTAssertNil(obsolete)
        desk.beforeValidate = {}
        try await h.deliver(payload(["a"]), path: path)
        let reply = await offer(true), next = try XCTUnwrap(reply)
        XCTAssertNotEqual(next["visit"], visit["visit"])
        XCTAssertEqual(saved, now)
        try await h.deliver(payload(["new"]), path: overview + since(next))
        await h.refuse("clear_digest", fields)
        try await h.ask("advance_digest", handle(next))
    }

    func testReentryAfterRenameAcceptsBothCompanionOrdersAndRefusesOldReplies() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        let h = await window(), path = "/v1/workspace/overview/summary?limit=25"
        let route = try NativeProjection.route(path, in: h.surface.routes)
        let json = #"{"schema_version":1,"tickets_page":{"tickets_available":false,"requests_available":true,"overview_request_count":"0","overview_requests":[]}}"#
        let reply = try SummaryReadHarness.projectedValue(json, fields: h.surface.replyFields, projects: [alpha])
        var visit = try await h.ask("begin_digest")
        for summaryFirst in [true, false] {
            let old = PageAddress(path, route: route), current = PageAddress(path, route: route)
            XCTAssertTrue(h.surface.accepts(old))
            h.surface.scope(to: [PageProject(id: "alpha", name: summaryFirst ? "New" : "Alpha"), beta])
            let prior = try handle(visit)
            visit = try await h.ask("begin_digest")
            XCTAssertTrue(h.surface.accepts(current))
            XCTAssertThrowsError(try h.surface.delivered(reply, for: old))
            if summaryFirst { try h.surface.delivered(reply, for: current) }
            try await h.deliver(payload(["a"]), path: overview + since(visit))
            if !summaryFirst { try h.surface.delivered(reply, for: current) }
            try await h.ask("open_inbox")
            await h.refuse("clear_digest", prior)
        }
        let stale = PageAddress(path, route: route)
        XCTAssertTrue(h.surface.accepts(stale))
        try await h.ask("begin_digest", ["project_id": "alpha"])
        XCTAssertThrowsError(try h.surface.delivered(reply, for: stale))
        await h.refuse("open_inbox")
        XCTAssertEqual(desk.openedInbox.count, 2)
    }

    func testProjectPreviewUsesServerNameOrderAndExactCounts() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        let projects = ["Zulu", "Echo", "Bay", "Cape", "Delta", "Acre"].enumerated().map { PageProject(id: String($0.offset), name: $0.element) }
        let h = await window(projects), visit = try await h.ask("begin_digest")
        let ranked = ["5", "2", "3", "4", "1", "0"] // Acre through Zulu, independent of bootstrap order.
        let path = try overview + since(visit)
        try await h.deliver(projectPage(ranked.map { ($0, "7") }), path: path)
        for project in projects.dropFirst() { try await h.ask("open_project", ["project_id": project.id]) }
        await h.refuse("open_project", ["project_id": "0"])
        XCTAssertEqual(desk.openedProjects, projects.dropFirst().map { PageID($0.id) })

        var rows = ranked.prefix(4).map { ($0, "9007199254740994") }
        rows += [("1", "9007199254740992"), ("0", "9007199254740993")]
        try await h.deliver(projectPage(rows), path: path)
        try await h.ask("open_project", ["project_id": "0"])
        await h.refuse("open_project", ["project_id": "1"])
        for invalid in [("0", "01"), ("5", "0"), ("foreign", "0")] {
            rows[5] = invalid
            do { try await h.deliver(projectPage(rows), path: path); XCTFail("Accepted invalid sixth row") } catch {}
            await h.refuse("open_project", ["project_id": "5"])
        }
    }

    func testSummarySearchRequestAndTicketDestinationsAreCurrentAndRevalidated() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        let h = await window()
        let visit = try await h.ask("begin_digest", ["project_id": "alpha"])
        let path = "/v1/workspace/overview/summary?limit=25&project_id=\(alpha.selector)&text=Need%20help"
        let exact = ["project_id": "alpha", "kind": "request", "id": "req-1"]
        let list = ["project_id": "alpha", "query": "Need help"]
        let ticket = ["project_id": "alpha", "task_id": "task-9"]
        let summary = """
        {"schema_version":1,"tickets_page":{"tickets_available":true,"requests_available":true,"matched_count":"1",
        "tasks":[{"id":"task-9","project_id":"alpha","key":"A-9","title":"Hit","revision":"2","status_id":"s1",
        "status_name":"Active","status_category":"active","readiness":"ready","tags":[],"archived":false}],
        "overview_request_count":"1","overview_requests":[{"project_id":"alpha","id":"req-1","kind":"request",
        "title":"Pick","state":"open","project_name":"Alpha","task_key":"A-3"}],"has_more":false}}
        """
        let preview = """
        {"schema_version":1,"item":{"summary":{"id":"req-1","project_id":"alpha","task_id":"task-8","revision":"1",
        "form_revision":"1","kind":"request","title":"Ask","status":"open","blocking":false,
        "created_at":"2026-12-26T17:00:00Z"},"description":"Body","fields":[],"answers":[],"target":null}}
        """
        try await h.deliver(summary, path: path)
        try await h.ask("open_inbox", list)
        XCTAssertEqual(desk.openedInbox.last?.3, "Need help")
        XCTAssertEqual(desk.openedInbox.last?.0, PageID("alpha"))
        await h.refuse("open_inbox", exact)
        try await h.deliver(preview, path: "/v1/projects/\(alpha.selector)/requests/req-1")
        try await h.ask("open_inbox", exact)
        XCTAssertNil(desk.openedInbox.last?.3)
        XCTAssertEqual(desk.openedInbox.last?.2, PageID("req-1"))
        await h.refuse("open_inbox", exact.merging(list) { $1 })
        await h.refuse("open_inbox", ["project_id": "beta", "query": "Need help"])
        try await h.ask("open_ticket", ticket)
        desk.allowTicket = false
        desk.allowRequest = false
        await h.refuse("open_ticket", ticket)
        await h.refuse("open_inbox", exact)
        desk.allowRequest = true
        desk.beforeValidate = { [weak surface = h.surface] in surface?.changed() }
        await h.refuse("open_inbox", exact)
        XCTAssertEqual(desk.openedInbox.count, 2)
        XCTAssertEqual(desk.openedTickets.count, 1)
        await h.refuse("advance_digest", try handle(visit))
    }

    func testOnlyDisplayedProjectsAndReviewTicketIDsCanOpen() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        let h = await window()
        let visit = try await h.ask("begin_digest")
        let review = #"{"project_id":"alpha","id":"rev-1","task_id":"task-5","key":"A-5","title":"Check","verdict":"pass","created_at":"2026-12-26T17:10:00Z"}"#
        let ticket = ["project_id": "alpha", "task_id": "task-5"]
        let project = ["project_id": "alpha"]
        await h.refuse("open_project", project)
        try await h.deliver(payload([], reviews: [review]), path: overview + since(visit))
        try await h.ask("open_project", project)
        try await h.ask("open_ticket", ticket)
        XCTAssertEqual(desk.openedTickets.map(\.1), [PageID("task-5")])
        desk.allowProject = false
        await h.refuse("open_project", project)
        desk.allowProject = true
        await h.refuse("open_project", ["project_id": "beta"])
        await h.refuse("open_ticket", ["project_id": "alpha", "task_id": "rev-1"])
        await h.refuse("open_ticket", ["project_id": "beta", "task_id": "task-5"])
        await h.refuse("policy_apply", project)
        await h.refuse("native_sheet", ["sheet": "project_settings", "project_id": "alpha"])
        h.surface.offer(h.makeRequest("open_ticket", ticket))
        XCTAssertEqual(desk.offered.last?.0, "Open ticket")
        let place = try SummaryReadHarness.projectedValue(#"{"group":"needs_active","query":"private"}"#,
                                                         fields: ["group", "query"], projects: [alpha])
        XCTAssertEqual(h.surface.kept(of: place), #"{"group":"needs_active","project":""}"#)
        desk.beforeValidate = { [weak surface = h.surface] in surface?.end() }
        await h.refuse("open_ticket", ticket)
        XCTAssertEqual(desk.openedTickets.count, 1)
    }

    func testForgedTimesBadRoutesAndMalformedRefreshNeverAllowProgress() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        let h = await window()
        await h.refuse("begin_digest", ["since": "2026-12-26T15:00:00Z"])
        let visit = try await h.ask("begin_digest")
        let path = try overview + since(visit)
        for bad in [overview + "2026-12-26T15:00:00Z", path + "&limit=1", path + "&project_id=" + alpha.selector,
                    "/v1/workspace/overview?surface=completed_since", "/v1/workspace/overview?surface=overview",
                    "/v1/workspace/overview?surface=needs_review&since=bad", "/v1/projects/\(alpha.selector)/requests/unseen"] {
            XCTAssertFalse(h.surface.accepts(PageAddress(bad, route: try NativeProjection.route(bad, in: h.surface.routes))))
        }
        XCTAssertThrowsError(try NativeProjection.route("/v1/commands/policy_apply", in: h.surface.routes))
        try await h.deliver(payload(["a"]), path: path)
        await h.refuse("advance_digest", try handle(visit).merging(["time": "0"]) { $1 })
        for bad in [payload(["a", "a"]), payload(["a"]).replacingOccurrences(of: "alpha", with: "foreign"),
                    payload(["a"]).replacingOccurrences(of: "workspace_version\":1", with: "workspace_version\":2")] {
            do { try await h.deliver(bad, path: path); XCTFail("Accepted malformed refresh") } catch {}
            await h.refuse("advance_digest", try handle(visit))
            await h.refuse("clear_digest", try handle(visit))
        }
        let sent = try await h.deliver(payload(["a"]).replacing(#""revision":"#, with: #""label":"private","revision":"#).replacing(#""groups":{"#, with: #""groups":{"tasks":{},"#), path: path)
        for other in ["label", "private", "tasks"] { XCTAssertFalse(String(describing: sent).contains(other), "Right for another answer only: " + other) }
        XCTAssertTrue(h.surface.replyFields.isDisjoint(with: ["key", "working_directory", "agent_rule_changes", "proof_id", "settings"]))
        XCTAssertEqual(saved, now.addingTimeInterval(-86_400))
    }

    private func projectPage(_ rows: [(String, String)], focused: Bool = false) -> String {
        let visible = rows.prefix(focused ? 50 : 20)
        let items = visible.map { id, count in
            #"{"id":"\#(id)","project_id":"\#(id)","ticket_count":"\#(count)"}"#
        }.joined(separator: ",")
        let more = rows.count > visible.count
        let next = more ? #""more""# : "null"
        let fields = #""rows":[\#(items)],"total":"\#(rows.count)","has_more":\#(more),"next_cursor":\#(next)"#
        if focused {
            return #"{"schema_version":1,"workspace_version":1,"surface":"project_counts",\#(fields)}"#
        }
        return #"{"schema_version":1,"workspace_version":1,"surface":"overview","groups":{"project_counts":{\#(fields)}}}"#
    }

    func testProjectPreviewAuthorizesTheServerTieWinnerUntilShowAllOrRefresh() async throws {
        defer { defaults.removePersistentDomain(forName: suite) }
        for fifth in ["Folder 5", "Folder 05", "Earlier cached name"] {
            let projects = (1...21).map { index in
                let name = index == 5 ? fifth : "Folder \(index == 6 ? 5 : index)"
                return PageProject(id: String(format: "p%02d", index), name: name)
            }
            let h = await window(projects), visit = try await h.ask("begin_digest")
            let path = try overview + since(visit)
            var ranked = projects.map { ($0.id, $0.id == "p01" ? "1" : "0") }
            ranked.swapAt(4, 5)
            try await h.deliver(projectPage(ranked), path: path)
            for (id, _) in ranked.prefix(5) { try await h.ask("open_project", ["project_id": id]) }
            await h.refuse("open_project", ["project_id": "p05"])
            XCTAssertEqual(Array(desk.openedProjects.suffix(5)), ranked.prefix(5).map { PageID($0.0) })
            try await h.deliver(projectPage(ranked, focused: true), path: "/v1/workspace/overview?surface=project_counts&limit=50")
            try await h.ask("open_project", ["project_id": "p06"])
            try await h.ask("open_project", ["project_id": "p05"])
            h.surface.changed()
            await h.refuse("open_project", ["project_id": "p06"])
            ranked.swapAt(4, 5)
            try await h.deliver(projectPage(ranked), path: path)
            try await h.ask("open_project", ["project_id": "p05"])
            await h.refuse("open_project", ["project_id": "p06"])
            h.surface.scope(to: projects.filter { $0.id != "p05" })
            await h.refuse("open_project", ["project_id": "p05"])
        }
    }

}
