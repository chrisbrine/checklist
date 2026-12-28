import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport

@MainActor
final class EpicCatalogTests: XCTestCase {
    func testScopedEpicCatalogSearchArchiveProgressAndExactMemberDetail() async throws {
        let fixture = try WatchFixture { request, reply, _ in Self.catalogResponse(request, reply) }
        defer { fixture.server.close() }
        let model = WatchModel(windowID: UUID())
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        model.selectProject(.init("p", "p"))
        model.selectTab(.epics)
        try await waitForWatch { model.epicNext == "active-next" }
        model.pageEpics(forward: true)
        try await waitForWatch { model.epics.value?.first?.id.id == "later" }
        model.pageEpics(forward: false)
        try await waitForWatch { model.epics.value?.first?.id.id == "first" }
        let firstPage = fixture.server.requests.filter { request in
            request.path == "/v1/projects/p/epics" && WatchFixture.args(request)["cursor"] == nil
        }
        XCTAssertEqual(firstPage.count, 2)
        XCTAssertEqual(firstPage.last?.headers["if-none-match"], Self.etag)

        model.setEpicSearch("  ancient plan  ")
        try await waitForWatch { model.epics.value?.isEmpty == true }
        model.setIncludesArchivedEpics(true)
        try await waitForWatch { model.epics.value?.first?.id.id == "match" }
        let match = try XCTUnwrap(model.epics.value?.first)
        XCTAssertNil(match.value["brief"].string)
        XCTAssertEqual(match.value["completed_count"].integer, 73)
        XCTAssertEqual(match.value["ticket_count"].integer, 93)
        XCTAssertFalse(model.epicPreviousAvailable)
        XCTAssertEqual(model.query.text, "")

        model.open(.epic(match.id))
        try await waitForWatch { model.detail.value?.members?.matched == 1 }
        let detail = try XCTUnwrap(model.detail.value)
        XCTAssertEqual(detail.primary["brief"].string, "Unabridged archived plan")
        XCTAssertEqual(detail.primary["revision"].integer, 9)
        XCTAssertEqual(detail.members?.tasks.map(\.id), [.init("p", "member")])
        model.setEpicArchived(true)
        try await waitForWatch { model.detail.value?.members?.tasks.first?.id.id == "closed-member" }
    }

    func testEpicCatalogCursorResetAndSelectionFence() async throws {
        let late = Record<LoopbackHTTPS.Reply>()
        let requests = Record<[String: String]>()
        let fixture = try WatchFixture { request, reply, _ in
            if Self.commonResponse(request, reply) { return true }
            let args = WatchFixture.args(request)
            switch request.path {
            case "/v1/projects/p/epics":
                requests.add(args)
                if args["text"] == "late" { late.add(reply) }
                else if args["cursor"] != nil { reply.json(409, ["error": ["code": "CURSOR_RESET"]]) }
                else { Self.page(reply, id: "initial", next: "expired") }
            case "/v1/projects/q/epics": Self.page(reply, id: "other", project: "q")
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        model.selectProject(.init("p", "p"))
        model.selectTab(.epics)
        try await waitForWatch { model.epicNext == "expired" }
        model.pageEpics(forward: true)
        try await waitForWatch { model.epics.value?.first?.id.id == "initial" }
        XCTAssertEqual(requests.values.map { $0["cursor"] }, [nil, "expired", nil])
        XCTAssertFalse(model.epicPreviousAvailable)

        model.setEpicSearch("late")
        try await waitForWatch { late.values.count == 1 }
        model.selectProject(.init("q", "q"))
        model.selectTab(.epics)
        Self.page(late.values[0], id: "former")
        try await waitForWatch { model.epics.value?.first?.id.id == "other" }
        XCTAssertEqual(model.epics.value?.first?.id.project, "q")
        XCTAssertEqual(model.epicSearch, "")
        XCTAssertNil(model.epicNext)
    }

    func testEpicUnavailableIsEmptyAndScopeRefusalStaysDenied() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            if Self.commonResponse(request, reply) { return true }
            guard request.path == "/v1/projects/p/epics" else { return false }
            switch WatchFixture.args(request)["text"] {
            case "denied": reply.json(404, ["error": ["code": "SCOPE_DENIED"]])
            case "absent": reply.json(501, ["error": ["code": "UNIMPLEMENTED"]])
            default: reply.json(404, ["error": ["code": "NOT_FOUND"]])
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        model.selectProject(.init("p", "p"))
        model.selectTab(.epics)
        try await waitForWatch { model.epics.value?.isEmpty == true }
        model.setEpicSearch("absent")
        try await waitForWatch { model.epics.value?.isEmpty == true }
        model.open(.epic(.init("p", "missing")))
        try await waitForWatch { model.detail.value != nil }
        XCTAssertTrue(model.detail.value?.issues.isEmpty == true)
        XCTAssertNil(model.detail.value?.members)
        model.close()
        model.setEpicSearch("denied")
        try await waitForWatch { if case .failed(.denied) = model.epics { true } else { false } }
        XCTAssertNil(model.epicNext)
        XCTAssertEqual(fixture.server.requests.count { $0.path == "/v1/projects/p/epics" }, 4)
    }

    private nonisolated static let etag = "\"1-" + String(repeating: "b", count: 64) + "\""

    private nonisolated static func commonResponse(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        switch request.path {
        case "/v1/projects": WatchFixture.projects(reply)
        case "/v1/tickets", "/v1/projects/p/tickets", "/v1/projects/q/tickets":
            let view = WatchFixture.view(WatchFixture.args(request))
            let tasks = if view["epic_id"] == "match" {
                [WatchFixture.record(view["surface"] == "archived" ? "closed-member" : "member", "p", "active", epic: "match")]
            } else { [[String: Any]]() }
            reply.json(WatchFixture.page(tasks: tasks, matched: tasks.count))
        default: return false
        }
        return true
    }

    private nonisolated static func catalogResponse(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        if commonResponse(request, reply) { return true }
        guard request.path == "/v1/projects/p/epics" else { return false }
        let args = WatchFixture.args(request)
        if args == ["epic_id": "match"] {
            reply.json(["data": ["groups": [["id": "match", "name": "Archived", "project_id": "p", "revision": 9,
                                             "brief": "Unabridged archived plan", "task_ids": ["member"], "archived": true]]]])
        } else if args["projection"] != "summary" {
            reply.json(400, ["error": ["code": "INVALID_INPUT"]])
        } else if args["text"] == "ancient plan" {
            if args["include_archived"] == "false" { reply.json(["data": ["groups": []]]) }
            else { page(reply, id: "match") }
        } else if args["cursor"] == "active-next" {
            page(reply, id: "later")
        } else if request.headers["if-none-match"] == etag {
            reply.send(304, headers: ["ETag": etag])
        } else {
            page(reply, id: "first", next: "active-next")
        }
        return true
    }

    private nonisolated static func page(_ reply: LoopbackHTTPS.Reply, id: String, project: String = "p", next: String? = nil) {
        let row: [String: Any] = ["id": id, "project_id": project, "name": id, "ticket_count": 93,
                                  "completed_count": 73, "archived": id == "match"]
        var data: [String: Any] = ["groups": [row]]
        if let next { data["next_cursor"] = next }
        reply.json(["data": data], headers: ["ETag": etag])
    }
}
