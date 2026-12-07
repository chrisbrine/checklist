import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport

@MainActor
final class WatchReadTests: XCTestCase {
    func testOneMiBTicketPageLoadsWithServerCounts() async throws {
        let size = 1024 * 1024
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets", "/v1/projects/p/tickets":
                var ticket = WatchFixture.record("large", "p", "active")
                ticket["brief"] = String(repeating: "a", count: size)
                reply.json(WatchFixture.page(tasks: [ticket], matched: 72, scoped: 178),
                           headers: ["Cache-Control": "no-store"])
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        try assertLargePage(model.tickets, size: size)

        model.selectProject(WatchID("p", "p"))
        try await waitForWatch { !model.tickets.isLoading }
        try assertLargePage(model.tickets, size: size)
        let requests = fixture.server.requests.filter { $0.path.hasSuffix("/tickets") }
        XCTAssertTrue(requests.contains { $0.path == "/v1/tickets" })
        XCTAssertTrue(requests.contains { $0.path == "/v1/projects/p/tickets" })
        XCTAssertTrue(requests.allSatisfy { WatchFixture.args($0)["limit"] == "25" })
    }

    func testOversizedStructuredReadUsesReadError() {
        XCTAssertEqual(WatchIssue(ClientError.responseTooLarge), .failed)
    }

    func testAppendUnionsOnlyProjectScopedTriageMembers() throws {
        let first = try page(members: ["shared"], tasks: [WatchFixture.record("shared", "p", "active")])
        let second = try page(members: ["shared", "next"], tasks: [
            WatchFixture.record("shared", "q", "review"),
            WatchFixture.record("shared", "p", "active"),
            WatchFixture.record("next", "p", "queued"),
        ])
        let merged = first.appending(second)
        let triage = try XCTUnwrap(merged.triages.first)
        XCTAssertEqual(merged.triages.count, 1)
        XCTAssertEqual(merged.tasks.map(\.id), [.init("p", "shared"), .init("q", "shared"), .init("p", "next")])
        XCTAssertEqual(merged.members(in: triage).map(\.id), [.init("p", "shared"), .init("p", "next")])
        XCTAssertEqual(merged.ordinary.map(\.id), [.init("q", "shared")])
        XCTAssertEqual(merged.matched, 31)
        XCTAssertEqual(merged.scoped, 50)
    }

    private func page(members: [String], tasks: [[String: Any]]) throws -> WatchTicketPage {
        var group = WatchFixture.dictionary(WatchFixture.triage)
        group["page_member_ids"] = members
        let body = try JSONSerialization.data(withJSONObject: WatchFixture.page(tasks: tasks, triages: [group]))
        let result = try JSONDecoder().decode(WatchValue.self, from: body)
        return try WatchTicketPage(result["data"], project: nil, excluding: [])
    }

    func testContinuationKeepsRowsAndRetriesOnlyOnRequest() async throws {
        let pending = Record<LoopbackHTTPS.Reply>()
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets":
                if WatchFixture.args(request)["cursor"] == "more" { pending.add(reply) }
                else { reply.json(WatchFixture.page(tasks: [WatchFixture.record("first", "p", "active")],
                                                    cursors: .init(next: "more"))) }
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let first = try XCTUnwrap(model.tickets.value)

        model.loadNextTicketPage("more", in: first.readID)
        model.loadNextTicketPage("more", in: first.readID)
        try await waitForWatch { pending.values.count == 1 }
        XCTAssertEqual(model.tickets.value?.tasks.map(\.id.id), ["first"])
        pending.values[0].json(503, ["error": ["code": "TEMPORARILY_UNAVAILABLE", "details": [:]]])
        try await waitForWatch { model.continuationIssue != nil }
        XCTAssertEqual(model.tickets.value?.next, "more")
        model.loadNextTicketPage("more", in: first.readID)
        XCTAssertNotNil(model.continuationIssue)

        model.loadNextTicketPage("more", in: first.readID, retry: true)
        try await waitForWatch { pending.values.count == 2 }
        pending.values[1].json(WatchFixture.page(tasks: [WatchFixture.record("second", "p", "queued")]))
        try await waitForWatch { model.tickets.value?.tasks.count == 2 }
        XCTAssertEqual(model.tickets.value?.tasks.map(\.id.id), ["first", "second"])
        XCTAssertNil(model.continuationIssue)
    }

    func testLateContinuationCannotCrossAFilterChange() async throws {
        let pending = Record<LoopbackHTTPS.Reply>()
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets":
                let arguments = WatchFixture.args(request)
                if arguments["cursor"] == "more" { pending.add(reply) }
                else {
                    let filtered = arguments["text"] != nil
                    let row = WatchFixture.record(filtered ? "filtered" : "first", "p", "active")
                    reply.json(WatchFixture.page(tasks: [row], cursors: .init(next: "more")))
                }
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let first = try XCTUnwrap(model.tickets.value)
        model.loadNextTicketPage("more", in: first.readID)
        try await waitForWatch { pending.values.count == 1 }

        var query = model.query
        query.text = "filtered"
        model.setQuery(query)
        try await waitForWatch { model.tickets.value?.tasks.first?.id.id == "filtered" }
        pending.values[0].json(WatchFixture.page(tasks: [WatchFixture.record("late", "p", "queued")]))
        model.loadNextTicketPage("more", in: first.readID)

        let filtered = try XCTUnwrap(model.tickets.value)
        model.loadNextTicketPage("more", in: filtered.readID)
        try await waitForWatch { pending.values.count == 2 }
        pending.values[1].json(WatchFixture.page(tasks: [WatchFixture.record("current", "p", "queued")]))
        try await waitForWatch { model.tickets.value?.tasks.count == 2 }
        XCTAssertEqual(model.tickets.value?.tasks.map(\.id.id), ["filtered", "current"])
    }

    func testRefreshCancelsOldContinuationAndRetainsRetryOnFailure() async throws {
        let firstReads = Record<Bool>()
        let refreshed = Record<LoopbackHTTPS.Reply>()
        let pending = Record<LoopbackHTTPS.Reply>()
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets":
                if WatchFixture.args(request)["cursor"] == "more" { pending.add(reply) }
                else if firstReads.add(true) == 1 {
                    reply.json(WatchFixture.page(tasks: [WatchFixture.record("first", "p", "active")],
                                                cursors: .init(next: "more")))
                } else { refreshed.add(reply) }
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let first = try XCTUnwrap(model.tickets.value)
        model.loadNextTicketPage("more", in: first.readID)
        try await waitForWatch { pending.values.count == 1 }

        model.refresh()
        try await waitForWatch { refreshed.values.count == 1 }
        model.loadNextTicketPage("more", in: first.readID)
        try await waitForWatch {
            await fixture.client.reads.keys.allSatisfy { $0.query.url.query?.contains("cursor=more") != true }
        }
        pending.values[0].json(WatchFixture.page(tasks: [WatchFixture.record("late", "p", "queued")]))
        refreshed.values[0].json(503, ["error": ["code": "TEMPORARILY_UNAVAILABLE", "details": [:]]])
        try await waitForWatch { model.continuationIssue == .stale }
        XCTAssertEqual(model.tickets.value?.tasks.map(\.id.id), ["first"])
        XCTAssertEqual(pending.values.count, 1)

        model.loadNextTicketPage("more", in: first.readID, retry: true)
        try await waitForWatch { pending.values.count == 2 }
        pending.values[1].json(WatchFixture.page(tasks: [WatchFixture.record("current", "p", "queued")]))
        try await waitForWatch { model.tickets.value?.tasks.map(\.id.id) == ["first", "current"] }
    }

    private func assertLargePage(_ load: WatchLoad<WatchTicketPage>, size: Int) throws {
        if case .failed(let issue) = load { XCTFail(issue.title) }
        let page = try XCTUnwrap(load.value)
        XCTAssertEqual(page.tasks.first?.value["brief"].string?.utf8.count, size)
        XCTAssertEqual(page.matched, 72)
        XCTAssertEqual(page.scoped, 178)
    }
}
