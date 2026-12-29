import ChecklistWorkspacePeople
import Foundation
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class CL1014PeopleETag304Tests: XCTestCase {
    private let alphaSel = PeopleHarness.alpha.selector

    func test304PreservesAgentsSurfaceDisplayedPeopleReceivedAndPagination() async throws {
        let desk = SpyPeopleDesk()
        let surface = AgentsSurface(projects: PeopleHarness.projects, desk: desk)
        await surface.prepare()
        let rosterBody = Data(#"{"data":\#(PeopleHarness.rosterJSON(nextCursor: "srv-roster-2"))}"#.utf8)
        let betaJSON = PeopleHarness.rosterJSON(project: "proj-beta")
            .replacingOccurrences(of: #""project_id":null"#, with: #""project_id":"proj-beta""#)
        let betaRoster = Data(#"{"data":\#(betaJSON)}"#.utf8)
        let pagedRecv = PeopleHarness.receivedJSON()
            .replacingOccurrences(of: #""has_more":false,"next_cursor":null"#, with: #""has_more":true,"next_cursor":"srv-recv-2""#)
        let recvBody = Data(#"{"data":\#(pagedRecv)}"#.utf8)
        let source = PageSource(fetch: { query in
            if query.path.contains("received") { return (recvBody, "\"recv-1\"") }
            if query.projectID == "proj-beta" { return (betaRoster, "\"beta-1\"") }
            return (rosterBody, "\"roster-1\"")
        }, text: { _ in "Plain preview" }, load: { _, _ in throw PageRefusal() })
        let scope = PageScope(PeopleHarness.projects)
        let reads = DesktopReads(surface: surface, rules: PageRules(surface), scope: scope, view: "v", source: source)

        let rosterPath = "/v1/agents/roster?view=work&limit=50"
        let recvPath = "/v1/agents/session-1/received?project_id=\(alphaSel)&limit=50"
        let r1 = try await reads.read(rosterPath, validator: "")
        let rosterTag = try XCTUnwrap(r1["etag"] as? String)
        let m1 = try await reads.read(recvPath, validator: "")
        let recvTag = try XCTUnwrap(m1["etag"] as? String)
        let recvCursor = try XCTUnwrap(PeopleHarness.bodyObject(m1)["next_cursor"] as? String)
        let countAfterWarm = await reads.projectCount

        // Filter away to beta (wipes DisplayedPeople), then return to All and session-1 hitting 304.
        _ = try await reads.read("/v1/agents/roster?project_id=\(PeopleHarness.beta.selector)&view=work&limit=50", validator: "")
        let r304 = try await reads.read(rosterPath, validator: rosterTag)
        XCTAssertEqual(r304["status"] as? Int, 304)
        let m304 = try await reads.read(recvPath, validator: recvTag)
        XCTAssertEqual(m304["status"] as? Int, 304)
        let countAfter304 = await reads.projectCount
        XCTAssertEqual(countAfter304, countAfterWarm + 1, "Both 304 revisits must skip re-decoding/projection")

        // Verify received_shown, message preview, Send note, and cursor continuity all succeed after 304.
        let shown = PageRequest(kind: "received_shown", fields: [
            "project_id": "proj-alpha", "session_id": "session-1", "first_delivery_id": "del-1", "next_cursor": recvCursor,
        ], view: UUID(), number: 1)
        XCTAssertNotNil(try surface.received(shown))
        let preview = try await reads.read("/v1/agents/session-1/received?project_id=\(alphaSel)&message_id=msg-1", validator: "")
        XCTAssertEqual(preview["body"] as? String, "Plain preview")
        _ = try await PeopleHarness.ask("native_sheet", ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1"],
                                        on: surface, scope: scope)
        XCTAssertEqual(desk.openedComposers.count, 1)
    }

    func test304PreservesActivitySurfacePendingSnapshotAndOpenTicket() async throws {
        let desk = SpyPeopleDesk()
        let surface = ActivitySurface(projects: PeopleHarness.projects, desk: desk)
        await surface.prepare()
        let body = Data(#"{"data":\#(PeopleHarness.activityJSON())}"#.utf8)
        let source = PageSource(fetch: { _ in (body, "\"act-1\"") }, load: { _, _ in throw PageRefusal() })
        let scope = PageScope(PeopleHarness.projects)
        let reads = DesktopReads(surface: surface, rules: PageRules(surface), scope: scope, view: "v", source: source)
        let path = "/v1/workspace/activity?limit=50"

        let first = try await reads.read(path, validator: "")
        let etag = try XCTUnwrap(first["etag"] as? String)
        let firstCount = await reads.projectCount
        XCTAssertEqual(firstCount, 1)

        // Promote first snapshot (clears pending[true]), then revalidate hitting 304.
        let place = try PeopleHarness.value(#"{"project":"","isExact":false,"activity":{"latest":true,"project":"proj-alpha","id":"evt-1"}}"#)
        XCTAssertNotNil(surface.kept(of: place))

        let hit = try await reads.read(path, validator: etag)
        XCTAssertEqual(hit["status"] as? Int, 304)
        let afterCount = await reads.projectCount
        XCTAssertEqual(afterCount, 1, "304 must skip re-decoding Activity payload")
        XCTAssertNotNil(surface.kept(of: place), "304 must restage pending[true] for ActivitySurface")
        _ = try await PeopleHarness.ask("open_ticket", ["project_id": "proj-alpha", "task_id": "task-7"], on: surface, scope: scope)
        XCTAssertEqual(desk.openedTickets.count, 1)
    }
}
