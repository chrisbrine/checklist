import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport

@MainActor
final class LivePatchTests: XCTestCase {
    func testCancellationErrorMapsToStaleNotFailed() { XCTAssertEqual(WatchIssue(CancellationError()), .stale) }

    func testResynchronizingPreservesLoadedPages() async throws {
        let titleState = Record<String>(); titleState.add("Original")
        let fixture = try makePatchFixture(listReads: Record<String>(), t2DetailReads: Record<String>(), titleState: titleState)
        defer { fixture.server.close() }
        let model = WatchModel(); let watch = try await fixture.start(model); defer { watch.cancel() }
        model.open(.ticket(.init("p", "t2"))); try await waitForWatch { model.detail.value?.primary["id"].string == "t2" }
        model.connectionStatus(.resynchronizing)
        XCTAssertEqual(model.status, .resynchronizing); XCTAssertEqual(model.projects.value?.count, 3)
        XCTAssertEqual(model.tickets.value?.tasks.first?.title, "Original"); XCTAssertEqual(model.detail.value?.primary["id"].string, "t2")
    }

    func testSingleTaskEventPatchesInPlaceAndMessageEventSkipsListReload() async throws {
        let listReads = Record<String>(), t2DetailReads = Record<String>(), titleState = Record<String>(); titleState.add("Before")
        let fixture = try makePatchFixture(listReads: listReads, t2DetailReads: t2DetailReads, titleState: titleState)
        try await runWatchedProject(fixture) { model, stream in
            try await waitForWatch { model.tickets.value?.tasks.count == 2 }
            model.open(.ticket(.init("p", "t2"))); try await waitForWatch { model.detail.value?.primary["id"].string == "t2" }
            let originalReadID = try XCTUnwrap(model.tickets.value?.readID)
            let (listBefore, detailBefore) = (listReads.values.count, t2DetailReads.values.count)
            titleState.add("Patched Title")
            stream.write(ActivityFrame.change("e1", cursor: "c1", project: "p", entity: .init(id: "t1", kind: "task"), kind: "task_updated") + ActivityFrame.checkpoint("c1"))
            try await waitForWatch { model.tickets.value?.tasks.first?.title == "Patched Title" }
            XCTAssertEqual(model.tickets.value?.readID, originalReadID)
            XCTAssertEqual([listReads.values.count, t2DetailReads.values.count], [listBefore, detailBefore])
            stream.write(ActivityFrame.change("e2", cursor: "c2", project: "p", entity: .init(id: "m1", kind: "message"), kind: "note_sent") + ActivityFrame.checkpoint("c2"))
            try await waitForWatch { t2DetailReads.values.count > detailBefore }
            XCTAssertEqual(listReads.values.count, listBefore)
        }
    }

    private func makePatchFixture(listReads: Record<String>, t2DetailReads: Record<String>, titleState: Record<String>) throws -> WatchFixture {
        try WatchFixture { request, reply, _ in
            let currentTitle = titleState.values.last ?? "Before"
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets", "/v1/projects/p/tickets": Self.replyPatchList(request, reply: reply, listReads: listReads, title: currentTitle)
            case "/v1/projects/p/tickets/t1": reply.json(["data": WatchFixture.record("t1", "p", "active", title: currentTitle)])
            case "/v1/projects/p/tickets/t2": t2DetailReads.add(request.path); reply.json(["data": WatchFixture.record("t2", "p", "queued", title: "Second")])
            case "/v1/projects/p/tickets/t2/relations": reply.json(["data": ["relations": []]])
            default: return false
            }
            return true
        }
    }
    nonisolated private static func replyPatchList(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, listReads: Record<String>, title: String) {
        let rows = [WatchFixture.record("t1", "p", "active", title: title), WatchFixture.record("t2", "p", "queued", title: "Second")]
        if let ids = WatchFixture.args(request)["ids"] { reply.json(WatchFixture.page(tasks: subsetRows(rows, ids: ids), matched: subsetRows(rows, ids: ids).count, scoped: 2)) }
        else { listReads.add(request.path); reply.json(WatchFixture.page(tasks: rows)) }
    }
    nonisolated private static func subsetRows(_ rows: [[String: Any]], ids: String) -> [[String: Any]] {
        let wanted = Set(ids.split(separator: ",").map(String.init)); return rows.filter { wanted.contains($0["id"] as? String ?? "") }
    }
    func testSameScopeTokenRefreshKeepsLiveStreamWithoutRebootstrap() async throws {
        let bootstraps = Record<String>()
        let fixture = try WatchFixture { request, reply, _ in
            if request.path == "/v1/projects" { WatchFixture.projects(reply); return true }
            if request.path == "/v1/tickets" { reply.json(WatchFixture.page(tasks: [WatchFixture.record("t1", "p", "active")])); return true }
            return false
        }
        defer { fixture.server.close() }; let model = WatchModel(); let watch = try await fixture.start(model); defer { watch.cancel() }
        for req in fixture.server.requests where req.path == "/v1/workspace/bootstrap" { bootstraps.add(req.path) }
        XCTAssertEqual(bootstraps.values.count, 1); fixture.device.permit(); try await fixture.client.refresh(); try await Task.sleep(for: .milliseconds(150))
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/workspace/bootstrap" }.count, 1)
        XCTAssertEqual(model.status, .current); XCTAssertEqual(model.tickets.value?.tasks.first?.id.id, "t1")
    }

    nonisolated private static func taskRow(_ id: String, _ title: String, _ category: String, _ priority: String, _ order: Int) -> [String: Any] {
        WatchFixture.record(id, "p", category, title: title).merging(["priority": priority, "order": order]) { _, b in b }
    }

    func testFilteredSortedBatchedIdsAndContinuationPreservation() async throws {
        let listReads = Record<String>(), deltaReads = Record<String>(), state = Record<(String, String)>(); state.add(("Alpha", "active"))
        let fixture = try WatchFixture { req, reply, _ in
            let (title, cat) = state.values.last ?? ("Alpha", "active")
            let t1 = Self.taskRow("t1", title, cat, "high", 1), t2 = Self.taskRow("t2", "Beta", "active", "normal", 2)
            if req.path == "/v1/projects" { WatchFixture.projects(reply); return true }
            guard req.path == "/v1/tickets" || req.path == "/v1/projects/p/tickets" else { return false }
            let args = WatchFixture.args(req)
            if let ids = args["ids"] {
                let rows = Self.subsetRows([t1, t2], ids: ids); deltaReads.add(ids); reply.json(WatchFixture.page(tasks: rows, matched: rows.count, scoped: 10)); return true
            }
            listReads.add(args["cursor"] ?? "p1")
            reply.json(args["cursor"] == "p2" ? WatchFixture.page(tasks: [t2], matched: 2, scoped: 10) : WatchFixture.page(tasks: [t1], matched: 2, scoped: 10, cursors: .init(next: "p2")))
            return true
        }
        try await runWatchedProject(fixture) { model, stream in
            var q = WatchQuery(project: "p"); q.status = "active"; q.order = .priority; model.setQuery(q)
            try await waitForWatch { model.tickets.value?.next == "p2" }
            let pageID = try XCTUnwrap(model.tickets.value?.readID)
            model.loadNextTicketPage("p2", in: pageID); try await waitForWatch { model.tickets.value?.loadedPages == 2 }
            let before = listReads.values.count; state.add(("Patched", "active"))
            stream.write(ActivityFrame.change("e1", cursor: "c1", project: "p", entity: .init(id: "t1", kind: "task"), kind: "task_updated")
                + ActivityFrame.change("e2", cursor: "c2", project: "p", entity: .init(id: "t2", kind: "task"), kind: "task_updated") + ActivityFrame.checkpoint("c2"))
            try await waitForWatch { model.tickets.value?.tasks.first?.title == "Patched" }
            XCTAssertEqual([deltaReads.values.count, listReads.values.count, model.tickets.value?.loadedPages ?? 0], [1, before, 2])
            XCTAssertEqual(model.tickets.value?.readID, pageID); state.add(("Moved", "queued"))
            stream.write(ActivityFrame.change("e3", cursor: "c3", project: "p", entity: .init(id: "t1", kind: "task"), kind: "task_updated") + ActivityFrame.checkpoint("c3"))
            try await waitForWatch { model.tickets.value?.tasks.map(\.id.id) == ["t2"] }
            XCTAssertEqual([listReads.values.count, model.tickets.value?.loadedPages ?? 0], [before, 2])
            stream.write(ActivityFrame.change("e4", cursor: "c4", project: "p", entity: .init(id: "g1", kind: "triage"), kind: "triage_updated") + ActivityFrame.checkpoint("c4"))
            try await waitForWatch { listReads.values.count >= before + 2 && model.tickets.value?.tasks.count == 2 }
            XCTAssertEqual([model.tickets.value?.loadedPages ?? 0, model.tickets.value?.tasks.count ?? 0], [2, 2])
        }
    }

    func testSourceFilterPreservesMultiSourceSecondaryProviderAndStateOnTitleEdit() async throws {
        let titleState = Record<String>(); titleState.add("Before Edit"); let listReads = Record<String>(), deltaReads = Record<String>()
        let fixture = try WatchFixture { req, reply, _ in
            let title = titleState.values.last ?? "Before Edit"
            if req.path == "/v1/projects" { WatchFixture.projects(reply); return true }
            guard req.path == "/v1/tickets" || req.path == "/v1/projects/p/tickets" else { return false }
            let row = WatchFixture.record("t1", "p", "active", title: title).merging([
                "source": ["provider_id": "github", "provider_name": "GitHub", "category": "code_host", "short_ref": "#12",
                           "external_key": "acme/app#12", "normalized_state": "open", "state_label": "Open", "more_count": 1],
            ]) { _, b in b }
            if let ids = WatchFixture.args(req)["ids"] { deltaReads.add(ids); reply.json(WatchFixture.page(tasks: [row], matched: 1, scoped: 1)); return true }
            listReads.add(req.path); var page = WatchFixture.page(tasks: [row], matched: 1, scoped: 1)
            page["sources"] = [["id": "github", "name": "GitHub", "count": 1], ["id": "sentry", "name": "Sentry", "count": 1]]
            reply.json(page); return true
        }
        try await runWatchedProject(fixture) { model, stream in
            var q = WatchQuery(project: "p"); q.sourceProvider = "sentry"; q.externalState = "closed"
            XCTAssertFalse(q.supportsDeltaPatch); model.setQuery(q)
            try await waitForWatch { model.tickets.value?.tasks.first?.title == "Before Edit" }
            titleState.add("Edited Title")
            stream.write(ActivityFrame.change("e-src", cursor: "c-src", project: "p", entity: .init(id: "t1", kind: "task"), kind: "task_updated") + ActivityFrame.checkpoint("c-src"))
            try await waitForWatch { model.tickets.value?.tasks.first?.title == "Edited Title" }
            XCTAssertEqual(model.tickets.value?.tasks.map(\.id.id), ["t1"]); XCTAssertTrue(deltaReads.values.isEmpty)
        }
    }

    private func runWatchedProject(_ fixture: WatchFixture, body: (WatchModel, LoopbackHTTPS.Reply) async throws -> Void) async throws {
        defer { fixture.server.close() }
        let model = WatchModel(); let watch = try await fixture.start(model); defer { watch.cancel() }
        model.selectProject(.init("p", "p"))
        try await body(model, try XCTUnwrap(fixture.streams.values.first))
    }
}
