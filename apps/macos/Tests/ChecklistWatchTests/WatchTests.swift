import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistWorkspaceWindow
import ChecklistOwner
@testable import ChecklistTransport
@testable import ChecklistWatchCore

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

    func testFetchTicketsAppendsPagesAndHandlesCursorReset() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            Self.routeTicketPages(request, reply)
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }

        XCTAssertEqual(model.projects.value?.map(\.id.id), ["p", "q", "old"])
        XCTAssertEqual(model.projects.value?.last?.value["archived"].bool, true)
        let scope = TicketFetchScope(generation: "1", denied: [])
        let first = try await fetchTickets(fixture.client, query: WatchQuery(), cursor: nil, scope: scope)
        XCTAssertFalse(first.reset)
        XCTAssertEqual(first.page.next, "global-next")
        let next = try await fetchTickets(fixture.client, query: WatchQuery(), cursor: "global-next", scope: scope)
        let combined = first.page.appending(next.page)
        XCTAssertEqual(combined.tasks.map(\.id), [.init("p", "same-id"), .init("q", "same-id")])
        let reset = try await fetchTickets(fixture.client, query: WatchQuery(project: "p"), cursor: "expired", scope: scope)
        XCTAssertTrue(reset.reset)
        XCTAssertEqual(reset.page.tasks.first?.id, WatchID("p", "active"))
    }

    nonisolated private static func routeTicketPages(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply
    ) -> Bool {
        let args = WatchFixture.args(request)
        switch request.path {
        case "/v1/projects":
            WatchFixture.projects(reply)
        case "/v1/tickets":
            if args["cursor"] == "global-next" {
                reply.json(WatchFixture.page(tasks: [WatchFixture.record("same-id", "q", "review"),
                    WatchFixture.record("same-id", "p", "active")]))
            } else {
                reply.json(WatchFixture.page(tasks: [WatchFixture.record("same-id", "p", "active")],
                                             cursors: .init(next: "global-next")))
            }
        case "/v1/projects/p/tickets":
            if args["cursor"] == "expired" {
                ActivityFrame.refuseCursor(reply)
            } else {
                reply.json(WatchFixture.page(tasks: [WatchFixture.record("active", "p", "active")],
                                             counts: .init(matched: 1)))
            }
        default: return false
        }
        return true
    }

    func testSelectionTracksActualAssigneeExpandedTriagesAndFocusStack() throws {
        let model = WatchModel()
        let project = WatchID("p", "p")
        model.selectProject(project)
        model.selectTab(.epics)
        model.selectProject(project, actualAssignee: "exact-session-2")
        XCTAssertEqual(model.tab, .tickets)
        XCTAssertEqual(model.query.status, "all")
        XCTAssertEqual(model.query.actualAssignee, "exact-session-2")

        model.selectProject(nil, actualAssignee: "exact-session-2")
        XCTAssertNil(model.selectedProject)
        XCTAssertEqual(model.query.actualAssignee, "exact-session-2")

        let triageID = WatchID("p", "triage")
        model.toggle(triageID)
        XCTAssertTrue(model.expandedTriages.contains(triageID))

        let epic = WatchDestination.epic(.init("p", "epic"))
        let ticket = WatchDestination.ticket(.init("p", "active"))
        model.open(epic)
        model.open(ticket)
        model.setPanel(.history)
        XCTAssertEqual(model.navigation.current?.panel, .history)
        model.back()
        XCTAssertEqual(model.navigation.focus, .row(ticket))
        model.close()
        XCTAssertEqual(model.navigation.focus, .row(epic))
    }

    func testSingleStreamInvalidatesAndConcealsRevocationWithoutListingReads() async throws {
        try await WatchFixture.withProjectsOnly { fixture, model in
            let stream = try XCTUnwrap(fixture.streams.values.first)
            model.selectProject(.init("p", "p"))
            model.open(.ticket(.init("p", "p-ticket")))
            let before = model.invalidationID
            stream.write(ActivityFrame.change("visible-ticket", cursor: "related", project: "p",
                                              entity: .init(id: "p-ticket", kind: "task")) + ActivityFrame.checkpoint("related"))
            try await waitForWatch { model.invalidationID != before }
            XCTAssertFalse(fixture.server.requests.contains { $0.path.contains("/tickets") || $0.path.contains("/epics") })

            stream.write(ActivityFrame.change("revoked", cursor: "removed", project: "p",
                                              entity: .init(id: nil, kind: "grant"), kind: "grant_revoked")
                         + ActivityFrame.checkpoint("removed"))
            try await waitForWatch { model.selectedProject == nil && model.projects.value?.map(\.id.project) == ["q", "old"] }
            XCTAssertNil(model.navigation.current)
            XCTAssertEqual(fixture.streams.values.count, 1)
        }
    }

    func testRefreshCannotRestoreRevokedProject() async throws {
        let rosterReads = Record<Bool>()
        let heldRefresh = Record<LoopbackHTTPS.Reply>()
        let replacementRoster = Record<LoopbackHTTPS.Reply>()
        let fixture = try WatchFixture { request, reply, _ in
            guard request.path == "/v1/projects" else { return false }
            switch rosterReads.add(true) {
            case 2: heldRefresh.add(reply)
            case 3: replacementRoster.add(reply)
            default: WatchFixture.projects(reply)
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let stream = try XCTUnwrap(fixture.streams.values.first)
        let qTicket = WatchDestination.ticket(.init("q", "q-ticket"))
        model.open(qTicket)

        model.refresh()
        try await waitForWatch { heldRefresh.values.count == 1 }
        stream.write(ActivityFrame.change("revoked", cursor: "removed", project: "p",
                                          entity: .init(id: nil, kind: "grant"), kind: "grant_revoked")
                     + ActivityFrame.checkpoint("removed"))
        try await waitForWatch { model.projects.value?.map(\.id.project) == ["q", "old"] }
        WatchFixture.projects(try XCTUnwrap(heldRefresh.values.first))

        try await waitForWatch { !replacementRoster.values.isEmpty }
        XCTAssertEqual(model.projects.value?.map(\.id.project), ["q", "old"], "The old roster restored a revoked project")
        XCTAssertEqual(model.navigation.current?.destination, qTicket)

        WatchFixture.projects(try XCTUnwrap(replacementRoster.values.first))
        try await waitForWatch { model.projects.value?.map(\.id.project) == ["q", "old"] }
    }
}
