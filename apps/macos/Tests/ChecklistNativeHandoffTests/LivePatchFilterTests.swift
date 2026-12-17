import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport
@testable import ChecklistWatchCore

@MainActor
final class LivePatchFilterTests: XCTestCase {
    private func makeRow(_ fields: [String: WatchValue]) throws -> WatchRow {
        try XCTUnwrap(WatchRow(.object(fields), project: "p"))
    }

    private func awaitState(_ check: () -> Bool) async throws {
        let limit = ContinuousClock.now + .seconds(5)
        while !check() && ContinuousClock.now < limit { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertTrue(check())
    }

    private func runWatch(
        route: @escaping OwnerFixture.Route,
        body: (WatchModel, LoopbackHTTPS.Reply) async throws -> Void
    ) async throws {
        let streams = Record<LoopbackHTTPS.Reply>()
        let fixture = try OwnerFixture { req, reply, svc in
            if req.path == "/v1/events" {
                reply.stream(); reply.write(ActivityFrame.ready("ready")); streams.add(reply); return true
            }
            if req.path == "/v1/projects" {
                reply.json(["data": ["projects": [["id": "p", "name": "Project P", "grant_generation": "1"]]]])
                return true
            }
            return route(req, reply, svc)
        }
        defer { fixture.server.close() }
        _ = try await fixture.client.probe(); fixture.device.permit()
        try await fixture.client.pair(approvalID: fixture.service.approval, code: fixture.service.code, confirmedServerID: fixture.service.serverID)
        let model = WatchModel(), client = fixture.client
        let watch = Task {
            try await client.watch { b, c, g in
                try await model.reconcile(b, changes: c, generation: g, client: client)
            } status: { s in await model.connectionStatus(s) }
        }
        defer { watch.cancel() }
        try await awaitState { model.status == .current }
        try await body(model, try XCTUnwrap(streams.values.first))
    }

    nonisolated private static func queryItem(_ req: LoopbackHTTPS.Request, _ name: String) -> String? {
        URLComponents(string: "https://localhost/?" + (req.query ?? ""))?.queryItems?.first { $0.name == name }?.value
    }

    nonisolated private static func ticketPage(
        tasks: [[String: Any]], triages: [[String: Any]] = [], ordinary: [String]? = nil
    ) -> [String: Any] {
        ["data": ["schema_version": 1, "tickets_page": [
            "tasks": tasks, "triages": triages, "ordinary_ids": ordinary ?? tasks.compactMap { $0["id"] as? String },
            "matched_count": tasks.count, "scoped_count": max(tasks.count, 1),
            "next_cursor": NSNull(), "previous_cursor": NSNull(), "has_more": false,
            "statuses": [], "tags": [], "epics": [], "filter_triages": [],
        ]]]
    }

    func testDeltaMatchesStatusReadyQueuedDraftAndNoneAllScopeFilters() throws {
        let readyQueued = try makeRow(["id": .string("r1"), "project_id": .string("p"),
                                       "status_category": .string("queued"), "readiness": .string("ready")])
        let draftQueued = try makeRow(["id": .string("d1"), "project_id": .string("p"),
                                       "status_category": .string("queued"), "readiness": .string("draft"),
                                       "epic_id": .string("ep-1"), "triage_id": .string("g1")])
        let draftActive = try makeRow(["id": .string("d2"), "project_id": .string("p"),
                                       "status_id": .string("active"), "status_category": .string("blocked"),
                                       "readiness": .string("draft")])
        var q = WatchQuery(project: "p")
        q.status = "ready"
        XCTAssertTrue(q.matches(readyQueued))
        XCTAssertFalse(q.matches(draftQueued))
        q.status = "queued"
        XCTAssertTrue(q.matches(readyQueued))
        XCTAssertTrue(q.matches(draftQueued))
        q.status = "draft"
        XCTAssertTrue(q.matches(draftQueued))
        XCTAssertTrue(q.matches(draftActive))
        q.status = "active"
        XCTAssertFalse(q.matches(draftActive))

        q = WatchQuery(project: "p"); q.epic = "none"; q.triage = "none"
        XCTAssertTrue(q.matches(readyQueued))
        XCTAssertFalse(q.matches(draftQueued))
        q.epic = "all"; q.triage = "all"
        XCTAssertTrue(q.matches(readyQueued))
        XCTAssertTrue(q.matches(draftQueued))

        q.plannedAssignee = "human"
        XCTAssertFalse(q.supportsDeltaPatch)
        q.plannedAssignee = "all"; q.actualAssignee = "session-1"
        XCTAssertFalse(q.supportsDeltaPatch)
        q.actualAssignee = "all"
        XCTAssertTrue(q.supportsDeltaPatch)

        var flat = WatchQuery(project: "p"); flat.grouping = .none
        let movedMember = try makeRow(["id": .string("d1"), "project_id": .string("p"),
                                       "status_category": .string("active"), "readiness": .string("ready"),
                                       "triage_id": .string("g1")])
        XCTAssertTrue(flat.orderOrGroupChanged(movedMember, over: draftQueued, grouped: true))
    }

    func testTriageFilteredSingleTicketEditAndMemberStatusReload() async throws {
        let listReads = Record<String>(), deltaReads = Record<String>(), detailHits = Record<String>()
        let state = Record<(String, String)>(); state.add(("Before", "active"))
        try await runWatch(route: { req, reply, _ in
            let (title, cat) = state.values.last ?? ("Before", "active")
            let t1: [String: Any] = ["id": "t1", "project_id": "p", "key": "P-1", "title": title,
                                     "status_category": cat, "status_name": cat.capitalized,
                                     "readiness": "ready", "triage_id": "g1", "revision": 2]
            let group: [String: Any] = ["id": "g1", "project_id": "p", "name": "Plan", "page_member_ids": ["t1"]]
            if req.path == "/v1/projects/p/tickets/t1" { detailHits.add(req.path); reply.json(["data": t1]); return true }
            guard req.path == "/v1/tickets" || req.path == "/v1/projects/p/tickets" else { return false }
            if let ids = Self.queryItem(req, "ids") {
                deltaReads.add(ids); reply.json(Self.ticketPage(tasks: [t1]))
            } else {
                listReads.add(req.path); reply.json(Self.ticketPage(tasks: [t1], triages: [group], ordinary: []))
            }
            return true
        }) { model, stream in
            model.selectProject(.init("p", "p"))
            var q = WatchQuery(project: "p"); q.triage = "g1"; q.grouping = .none; model.setQuery(q)
            try await awaitState { model.tickets.value?.tasks.first?.triageID == "g1".opaqueID }
            let pageID = try XCTUnwrap(model.tickets.value?.readID)
            let before = listReads.values.count

            state.add(("Edited", "active"))
            stream.write(ActivityFrame.change("e1", cursor: "c1", project: "p", entity: .init(id: "t1", kind: "task"), kind: "task_updated")
                + ActivityFrame.checkpoint("c1"))
            try await awaitState { model.tickets.value?.tasks.first?.title == "Edited" }
            XCTAssertEqual([deltaReads.values, detailHits.values], [["t1"], []])
            XCTAssertEqual(listReads.values.count, before)
            XCTAssertEqual(model.tickets.value?.readID, pageID)

            state.add(("Edited", "review"))
            stream.write(ActivityFrame.change("e2", cursor: "c2", project: "p", entity: .init(id: "t1", kind: "task"), kind: "task_updated")
                + ActivityFrame.checkpoint("c2"))
            try await awaitState { listReads.values.count > before && model.tickets.value?.tasks.first?.category == "review" }
        }
    }

    func testAssigneeFilterFallsBackToFullReloadInsteadOfEvicting() async throws {
        let listReads = Record<String>(), deltaReads = Record<String>(), titleState = Record<String>()
        titleState.add("Assigned")
        try await runWatch(route: { req, reply, _ in
            let t1: [String: Any] = ["id": "t1", "project_id": "p", "key": "P-1",
                                     "title": titleState.values.last ?? "Assigned",
                                     "status_category": "active", "status_name": "In progress",
                                     "holder_display": "Codex", "revision": 2]
            guard req.path == "/v1/tickets" || req.path == "/v1/projects/p/tickets" else { return false }
            if let ids = Self.queryItem(req, "ids") { deltaReads.add(ids) } else { listReads.add(req.path) }
            reply.json(Self.ticketPage(tasks: [t1]))
            return true
        }) { model, stream in
            model.selectProject(.init("p", "p"), actualAssignee: "session-42")
            try await awaitState { model.tickets.value?.tasks.first?.title == "Assigned" }
            let before = listReads.values.count
            titleState.add("Still Assigned")
            stream.write(ActivityFrame.change("e1", cursor: "c1", project: "p", entity: .init(id: "t1", kind: "task"), kind: "task_updated")
                + ActivityFrame.checkpoint("c1"))
            try await awaitState { model.tickets.value?.tasks.first?.title == "Still Assigned" }
            XCTAssertEqual(deltaReads.values.count, 0)
            XCTAssertGreaterThan(listReads.values.count, before)
        }
    }
}
