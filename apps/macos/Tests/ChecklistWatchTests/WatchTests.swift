import AppKit
import SwiftUI
import XCTest
@testable import ChecklistApp
import ChecklistOwner
@testable import ChecklistTransport

@MainActor
final class WatchTests: XCTestCase {
    func testTicketProjectionUsesByteDistinctProjectAndMemberIDs() throws {
        let composed = "health-é"
        let decomposed = "health-e\u{301}"
        let triage = ["id": "triage", "project_id": composed, "page_member_ids": [composed]] as [String: Any]
        let tasks = [WatchFixture.record(composed, composed, "active"),
                     WatchFixture.record(decomposed, composed, "active"),
                     WatchFixture.record(composed, decomposed, "active")]
        let envelope = WatchFixture.page(tasks: tasks, triages: [triage], ordinary: [decomposed])
        let value = try JSONDecoder().decode(WatchValue.self, from: JSONSerialization.data(withJSONObject: envelope))["data"]
        let scoped = try WatchTicketPage(value, project: composed, excluding: [])
        let listedTriage = try XCTUnwrap(scoped.triages.first)
        XCTAssertEqual(scoped.tasks.count, 2)
        XCTAssertEqual(scoped.members(in: listedTriage).map { Data($0.id.id.utf8) }, [Data(composed.utf8)])
        XCTAssertEqual(scoped.ordinary.map { Data($0.id.id.utf8) }, [Data(decomposed.utf8)])
        let visible = try WatchTicketPage(value, project: nil, excluding: [composed.opaqueID])
        XCTAssertEqual(visible.tasks.map { Data($0.id.project.utf8) }, [Data(decomposed.utf8)])
    }

    func testCrossProjectPagingAndScopedFilterReset() async throws {
        let wire = Record<[String: String]>()
        let fixture = try WatchFixture { request, reply, _ in
            Self.routeCrossProjectPaging(request, reply, wire: wire)
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }

        XCTAssertEqual(model.projects.value?.map(\.id.id), ["p", "q", "old"])
        XCTAssertEqual(model.projects.value?.last?.value["archived"].bool, true)
        XCTAssertEqual(model.tickets.value?.matched, 31)
        XCTAssertEqual(model.tickets.value?.scoped, 50)
        XCTAssertEqual(model.tickets.value?.tasks.first?.id, WatchID("p", "same-id"))
        model.loadNextTicketPage("global-next", in: try XCTUnwrap(model.tickets.value).readID)
        try await waitForWatch { model.tickets.value?.tasks.map(\.id) == [.init("p", "same-id"), .init("q", "same-id")] }

        model.selectProject(WatchID("p", "p"))
        try await waitForWatch { model.tickets.value?.next == "p-next" }
        XCTAssertEqual(model.tickets.value?.facets["tags"]?.first?.title, "Tools")
        model.loadNextTicketPage("p-next", in: try XCTUnwrap(model.tickets.value).readID)
        try await waitForWatch { model.tickets.value?.next == nil && model.tickets.value != nil }

        var query = model.query
        query.text = "café + verification"
        query.status = "active"
        query.tag = "tag-a"
        query.epic = "epic"
        query.triage = "triage"
        model.setQuery(query, debounce: true)
        try await waitForWatch { model.tickets.value?.matched == 0 }
        XCTAssertEqual(model.tickets.value?.triages.first?.id, WatchID("p", "triage"))
        XCTAssertTrue(model.tickets.value?.tasks.isEmpty == true)
        XCTAssertEqual(wire.values.last, [
            "surface": "tickets", "group_by": "status", "order_by": "manual", "status_filter": "active",
            "tag_filter": "tag-a", "epic_id": "epic", "triage_id": "triage", "text": "café + verification",
        ])
        let filtered = try XCTUnwrap(model.tickets.value)
        model.loadNextTicketPage("expired", in: filtered.readID)
        try await waitForWatch { model.pageNotice != nil }
        XCTAssertEqual(model.tickets.value?.matched, 0)
        XCTAssertNotEqual(model.tickets.value?.readID, filtered.readID)

        query.archived = true
        query.status = "all"
        model.setQuery(query)
        try await waitForWatch { wire.values.last?["surface"] == "archived" && model.tickets.value != nil }
        XCTAssertEqual(wire.values.first?["surface"], "tickets")
    }

    nonisolated private static func routeCrossProjectPaging(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
        wire: Record<[String: String]>
    ) -> Bool {
        let args = WatchFixture.args(request)
        let view = WatchFixture.view(args)
        switch request.path {
        case "/v1/projects":
            WatchFixture.projects(reply)
        case "/v1/tickets":
            wire.add(view)
            if args["cursor"] == "global-next" {
                reply.json(WatchFixture.page(tasks: [WatchFixture.record("same-id", "q", "review"),
                    WatchFixture.record("same-id", "p", "active")]))
            } else {
                reply.json(WatchFixture.page(tasks: [WatchFixture.record("same-id", "p", "active")],
                                             cursors: .init(next: "global-next")))
            }
        case "/v1/projects/p/tickets":
            wire.add(view.merging(["text": args["text"] ?? ""]) { first, _ in first })
            if args["cursor"] == "expired" {
                ActivityFrame.refuseCursor(reply)
            } else {
                let triage = WatchFixture.dictionary(WatchFixture.triage)
                let searching = args["text"] == "café + verification"
                reply.json(WatchFixture.page(tasks: searching ? [] : [WatchFixture.record("active", "p", "active")],
                                             triages: searching ? [triage] : [], matched: searching ? 0 : 1,
                                             cursors: .init(
                                                 next: searching ? "expired" : args["cursor"] == nil ? "p-next" : nil,
                                                 previous: args["cursor"] == "p-next" ? "p-first" : nil)))
            }
        default: return false
        }
        return true
    }

    func testCurrentWorkUsesTicketsActualAssigneeInProjectAndAllTickets() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets", "/v1/projects/p/tickets":
                let project = request.path == "/v1/tickets" ? "q" : "p"
                let view = WatchFixture.view(WatchFixture.args(request))
                let id = view["actual_assignee"] == "exact-session-2" ? "claimed" : "unfiltered"
                reply.json(WatchFixture.page(tasks: [WatchFixture.record(id, project, "review")]))
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let project = WatchID("p", "p")
        model.selectProject(project)
        try await waitForWatch { model.tickets.value?.tasks.first?.id == WatchID("p", "unfiltered") }
        model.selectTab(.epics)
        model.selectProject(project, actualAssignee: "exact-session-2")
        try await waitForWatch { model.tickets.value?.tasks.first?.id == WatchID("p", "claimed") }
        XCTAssertEqual(model.tab, .tickets)
        XCTAssertEqual(model.query.status, "all")

        model.selectProject(nil, actualAssignee: "exact-session-2")
        try await waitForWatch { model.tickets.value?.tasks.first?.id == WatchID("q", "claimed") }
        XCTAssertNil(model.selectedProject)

        var query = model.query
        query.actualAssignee = nil
        model.setQuery(query)
        try await waitForWatch { model.tickets.value?.tasks.first?.id == WatchID("q", "unfiltered") }
        await fixture.client.close()
    }

    func testRetainedTriageBatchEpicHistoryAndFocus() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            Self.routeRetainedTriage(request, reply)
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        model.selectProject(.init("p", "p"))
        try await waitForWatch { model.tickets.value?.tasks.count == 4 }
        let page = try XCTUnwrap(model.tickets.value)
        let triage = try XCTUnwrap(page.triages.first)
        XCTAssertEqual(page.members(in: triage).map(\.category), ["active", "queued", "review"])
        XCTAssertEqual(statusGroups(page.tasks, activeOnly: true).flatMap(\.rows).map(\.id.id), ["active", "solo"])
        XCTAssertEqual(statusCounts(triage, activeOnly: true), "In progress 3")
        XCTAssertEqual(page.matched, 20)
        model.toggle(triage.id)
        XCTAssertTrue(model.expandedTriages.contains(triage.id))

        try await assertRetainedTriageAndBatch(in: model, triageID: triage.id)

        model.selectTab(.epics)
        try await waitForWatch { model.epicNext == "epics-next" }
        model.pageEpics(forward: true)
        try await waitForWatch { model.epics.value?.first?.id.id == "epic" }
        let epic = WatchDestination.epic(.init("p", "epic"))
        model.open(epic)
        try await waitForWatch { model.detail.value?.members?.matched == 1 }
        XCTAssertEqual(model.detail.value?.primary.text("brief"), "Ship the tools")
        let member = try XCTUnwrap(model.detail.value?.members?.tasks.first)
        XCTAssertEqual(member.epic, .init("p", "epic"))
        let ticket = WatchDestination.ticket(member.id)
        model.open(ticket)
        try await waitForWatch { model.detail.value?.primary["id"].string == member.id.id }
        model.setPanel(.evidence)
        try await waitForWatch { model.detail.value?.sections["Work & evidence"] != nil }
        XCTAssertEqual(model.detail.value?.sections["Work & evidence"]?["collections"]["reviews"].array.first?["manifest_id"].string,
                       "manifest-old")

        model.setPanel(.history)
        try await waitForWatch { model.detail.value?.next == "history-next" }
        XCTAssertEqual(model.detail.value?.sections["History"]?["messages"].array.compactMap { $0["delivery_state"].string },
                       ["saved_for_pickup", "queued", "acknowledged"])
        model.pageDetail(forward: true)
        try await waitForWatch { model.detail.value?.sections["History"]?["events"].array.first?["event_id"].string == "second" }
        XCTAssertTrue(model.detailPreviousAvailable)
        model.pageDetail(forward: false)
        try await waitForWatch { model.detail.value?.next == "history-next" }
        XCTAssertFalse(model.detailPreviousAvailable)
        model.back()
        XCTAssertEqual(model.navigation.focus, .row(ticket))
        model.close()
        XCTAssertEqual(model.navigation.focus, .row(epic))
    }

    private func assertRetainedTriageAndBatch(in model: WatchModel, triageID: WatchID) async throws {
        let triageDestination = WatchDestination.triage(triageID)
        model.open(triageDestination)
        try await waitForWatch { model.detail.value?.primary.text("name") == "Release plan" }
        XCTAssertEqual(model.detail.value?.primary["membership_history"].array.first?["task_id"].string, "prior")
        XCTAssertEqual(model.detail.value?.sections["Batches"]?["batches"].array.first?["id"].string, "fixed")
        let batch = WatchDestination.batch(.init("p", "fixed"))
        model.open(batch)
        try await waitForWatch { model.detail.value?.primary.text("id") == "fixed" }
        XCTAssertEqual(model.detail.value?.primary["members"].array.first?["manifest_id"].string, "manifest-old")
        model.back()
        XCTAssertEqual(model.navigation.current?.destination, triageDestination)
        XCTAssertEqual(model.navigation.focus, .row(batch))
        model.close()
        XCTAssertEqual(model.navigation.focus, .row(triageDestination))
    }

    nonisolated private static func routeRetainedTriage(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply
    ) -> Bool {
        let args = WatchFixture.args(request)
        switch request.path {
        case "/v1/projects": WatchFixture.projects(reply)
        case "/v1/tickets": reply.json(WatchFixture.page(tasks: []))
        case "/v1/projects/p/tickets":
            let view = WatchFixture.view(args)
            if view["epic_id"] == "epic" {
                reply.json(WatchFixture.page(tasks: [WatchFixture.record("active", "p", "active")], matched: 1))
            } else {
                let tasks = [WatchFixture.record("active", "p", "active"), WatchFixture.record("queued", "p", "queued"),
                             WatchFixture.record("review", "p", "review"), WatchFixture.record("solo", "p", "active")]
                reply.json(WatchFixture.page(tasks: tasks, triages: [WatchFixture.dictionary(WatchFixture.triage)],
                                             ordinary: ["solo"], matched: 20))
            }
        case "/v1/projects/p/triages" where args["triage_id"] == "triage" && args["include_archived"] == "true":
            reply.json(["data": ["groups": [["id": "triage", "project_id": "p", "name": "Release plan", "plan": true,
                                               "purpose": "Qualification", "members": [WatchFixture.record("active", "p", "active")],
                                               "membership_history": [["task_id": "prior", "exited_at": "earlier"]]]]]])
        case "/v1/projects/p/batches" where args["triage_id"] == "triage":
            reply.json(["data": ["batches": [["id": "fixed", "state": "submitted"]]]])
        case "/v1/projects/p/batches/fixed":
            reply.json(["data": ["batch": ["id": "fixed", "project_id": "p", "members": [
                ["task_id": "prior", "manifest_id": "manifest-old", "verdict": "pass"],
            ]]]])
        case "/v1/projects/p/epics":
            if args["epic_id"] == "epic" || args["cursor"] == "epics-next" {
                reply.json(["data": ["groups": [["brief": args["epic_id"] == "epic" ? "Ship the tools" : "",
                                                 "id": "epic", "name": "Release tools", "project_id": "p", "task_ids": ["active"]]]]])
            } else {
                reply.json(["data": ["groups": [["id": "different", "name": "Different Epic"]],
                                     "next_cursor": "epics-next"]])
            }
        default: return routeRetainedTicket(request.path, reply, args: args)
        }
        return true
    }

    nonisolated private static func routeRetainedTicket(
        _ path: String, _ reply: LoopbackHTTPS.Reply, args: [String: String]
    ) -> Bool {
        switch path {
        case "/v1/projects/p/tickets/active": reply.json(["data": WatchFixture.record("active", "p", "active")])
        case "/v1/projects/p/tickets/active/relations": reply.json(["data": ["relations": []]])
        case "/v1/projects/p/tickets/active/context":
            let verdict = ["id": "review-old", "manifest_id": "manifest-old", "verdict": "pass", "project_id": "p", "task_id": "active"]
            reply.json(["data": ["task": WatchFixture.record("active", "p", "active"), "project_id": "p", "collections": ["reviews": [verdict]]]])
        case "/v1/projects/p/tickets/active/health": reply.json(["data": ["state": "progressing"]])
        case "/v1/projects/p/history" where args["task_id"] == "active":
            if args["cursor"] == "history-next" {
                reply.json(["data": ["events": [["event_id": "second"]], "messages": [], "has_more": false]])
            } else {
                reply.json(["data": ["events": [["event_id": "first"], ["event_id": "second-new"]],
                                     "messages": [["id": "m1", "delivery_state": "saved_for_pickup"],
                                                  ["id": "m2", "delivery_state": "queued"],
                                                  ["id": "m3", "delivery_state": "acknowledged"]],
                                     "has_more": true, "next_cursor": "history-next"]])
            }
        default: return false
        }
        return true
    }

    func testSingleStreamRevalidatesVisibleQueriesAndConcealsRevocation() async throws {
        let reads = Record<String>()
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets", "/v1/projects/p/tickets":
                let count = reads.add(request.path)
                reply.json(WatchFixture.page(tasks: [WatchFixture.record("p-ticket", "p", "active", title: "read \(count)")]))
            case "/v1/projects/p/tickets/p-ticket":
                reply.json(["data": WatchFixture.record("p-ticket", "p", "active")])
            case "/v1/projects/p/tickets/p-ticket/relations":
                reply.json(["data": ["relations": []]])
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let stream = try XCTUnwrap(fixture.streams.values.first)
        model.selectProject(.init("p", "p"))
        try await waitForWatch { model.tickets.value?.tasks.first?.title == "read 2" }
        stream.write(ActivityFrame.change("other-project", cursor: "unrelated", project: "q"))
        stream.write(ActivityFrame.change("visible-ticket", cursor: "related", project: "p", entity: .init(id: "p-ticket", kind: "task")) + ActivityFrame.checkpoint("related"))
        try await waitForWatch { model.tickets.value?.tasks.first?.title == "read 3" }
        XCTAssertEqual(reads.values, ["/v1/tickets", "/v1/projects/p/tickets", "/v1/projects/p/tickets"])
        model.open(.ticket(.init("p", "p-ticket")))
        try await waitForWatch { model.detail.value != nil }

        stream.write(ActivityFrame.change("revoked", cursor: "removed", project: "p", entity: .init(id: nil, kind: "grant"), kind: "grant_revoked") + ActivityFrame.checkpoint("removed"))
        try await waitForWatch { model.selectedProject == nil && model.tickets.value?.tasks.isEmpty == true }
        XCTAssertNil(model.navigation.current)
        XCTAssertFalse(model.projects.value?.contains { $0.id.project == "p" } ?? true)
        XCTAssertEqual(fixture.streams.values.count, 1)
    }

    func testAllTicketsRefreshCannotRestoreRevokedRows() async throws {
        let rosterReads = Record<Bool>()
        let ticketReads = Record<Bool>()
        let detailReads = Record<Bool>()
        let heldDetail = Record<LoopbackHTTPS.Reply>()
        let replacementRoster = Record<LoopbackHTTPS.Reply>()
        let replacementTickets = Record<LoopbackHTTPS.Reply>()
        let detailPath = "/v1/projects/q/tickets/q-ticket"
        let fixture = try WatchFixture { request, reply, _ in
            let q = WatchFixture.record("q-ticket", "q", "active")
            switch request.path {
            case "/v1/projects":
                if rosterReads.add(true) == 3 { replacementRoster.add(reply) }
                else { WatchFixture.projects(reply) }
            case "/v1/tickets":
                if ticketReads.add(true) == 3 { replacementTickets.add(reply) }
                else { reply.json(WatchFixture.page(tasks: [WatchFixture.record("p-ticket", "p", "active"), q])) }
            case detailPath:
                if detailReads.add(true) == 2 { heldDetail.add(reply) }
                else { reply.json(["data": q]) }
            case detailPath + "/relations":
                reply.json(["data": ["relations": []]])
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let stream = try XCTUnwrap(fixture.streams.values.first)
        let qTicket = WatchDestination.ticket(.init("q", "q-ticket"))
        XCTAssertNil(model.selectedProject)
        XCTAssertEqual(model.tickets.value?.tasks.map(\.id.project), ["p", "q"])
        model.open(qTicket)
        try await waitForWatch { model.detail.value != nil }

        model.refresh()
        try await waitForWatch {
            guard rosterReads.values.count == 2, ticketReads.values.count == 2, heldDetail.values.count == 1 else {
                return false
            }
            // The transport has returned both global reads. Only the detail is still in flight.
            let activePaths = await fixture.client.reads.keys.map { $0.query.url.path }
            return activePaths == [detailPath]
        }
        stream.write(ActivityFrame.change("revoked", cursor: "removed", project: "p", entity: .init(id: nil, kind: "grant"), kind: "grant_revoked") + ActivityFrame.checkpoint("removed"))
        try await waitForWatch { model.projects.value?.map(\.id.project) == ["q", "old"] && model.tickets.isLoading }
        try XCTUnwrap(heldDetail.values.first).json(["data": WatchFixture.record("q-ticket", "q", "active")])

        // Withhold replacement reads so an old publication cannot be hidden by revalidation.
        try await waitForWatch { !replacementRoster.values.isEmpty && !replacementTickets.values.isEmpty }
        XCTAssertEqual(model.projects.value?.map(\.id.project), ["q", "old"], "The old roster restored a revoked project")
        XCTAssertTrue(model.tickets.isLoading, "The old global page published after revocation")
        XCTAssertEqual(model.navigation.current?.destination, qTicket)

        WatchFixture.projects(try XCTUnwrap(replacementRoster.values.first))
        try XCTUnwrap(replacementTickets.values.first).json(WatchFixture.page(tasks: [
            WatchFixture.record("p-ticket", "p", "active"), WatchFixture.record("q-ticket", "q", "active"),
        ]))
        try await waitForWatch { model.tickets.value != nil }
        XCTAssertEqual(model.projects.value?.map(\.id.project), ["q", "old"])
        XCTAssertEqual(model.tickets.value?.tasks.map(\.id.project), ["q"])
    }
}
