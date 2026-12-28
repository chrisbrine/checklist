import ChecklistWorkspacePeople
import Foundation
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class ActivitySurfaceTests: XCTestCase {
    private let alphaSel = PeopleHarness.alpha.selector
    private let betaSel = PeopleHarness.beta.selector

    func testClosedRouteQueryFieldsAndDTOBounds() async throws {
        let desk = SpyPeopleDesk(), source = ScriptedPeopleSource()
        let surface = ActivitySurface(projects: PeopleHarness.projects, desk: desk)
        let (reads, _) = PeopleHarness.reads(for: surface, source: source)

        let allowed = [
            "/v1/workspace/activity?limit=50",
            "/v1/workspace/activity?project_id=\(alphaSel)&text=review+passed&limit=25",
            "/v1/workspace/activity?text=\(String(repeating: "a", count: 4_000))",
        ]
        for path in allowed {
            XCTAssertNoThrow(try NativeProjection.route(path, in: surface.routes), path)
        }
        let refusedRoutes = [
            "/v1/agents/roster",
            "/v1/workspace/overview?surface=overview",
            "/v1/commands/task_edit",
            "/v1/workspace/activity?limit=0",
            "/v1/workspace/activity?limit=51",
            "/v1/workspace/activity?view=work",
            "/v1/workspace/activity?text=\(String(repeating: "a", count: 4_001))",
            "/v1/workspace/activity?text=bad%00text",
        ]
        for path in refusedRoutes {
            XCTAssertThrowsError(try NativeProjection.route(path, in: surface.routes), path)
        }

        await source.setJSON(PeopleHarness.activityJSON())
        _ = try await reads.read("/v1/workspace/activity?limit=50", validator: "")

        let badPayloads = [
            #"{"schema_version":1,"workspace_version":1,"surface":"activity","project_id":null,"rows":[{"id":"e1","project_id":"proj-alpha","kind":"ok","created_at":"2026-12-26T17:15:00Z","data":{"secret":"no"}}],"total":"1","has_more":false,"next_cursor":null,"previous_cursor":null}"#,
            #"{"schema_version":1,"workspace_version":2,"surface":"activity","project_id":null,"rows":[],"total":"0","has_more":false,"next_cursor":null,"previous_cursor":null}"#,
            #"{"schema_version":1,"workspace_version":1,"surface":"overview","project_id":null,"rows":[],"total":"0","has_more":false,"next_cursor":null,"previous_cursor":null}"#,
            #"{"schema_version":1,"workspace_version":1,"surface":"activity","project_id":null,"rows":[{"id":"e1","project_id":"proj-alpha","kind":"\#(String(repeating: "k", count: 129))","created_at":"2026-12-26T17:15:00Z","data":{}}],"total":"1","has_more":false,"next_cursor":null,"previous_cursor":null}"#,
            #"{"schema_version":1,"workspace_version":1,"surface":"activity","project_id":null,"rows":[{"id":"e1","project_id":"proj-alpha","kind":"ok","created_at":"2026-12-26T17:15:00Z","data":{"reason":"\#(String(repeating: "r", count: 257))"}}],"total":"1","has_more":false,"next_cursor":null,"previous_cursor":null}"#,
            PeopleHarness.activityJSON(rowProject: "proj-foreign"),
        ]
        for bad in badPayloads {
            await source.setJSON(bad)
            do { _ = try await reads.read("/v1/workspace/activity?limit=50", validator: ""); XCTFail("Accepted bad activity") } catch {}
        }
    }

    func testBidirectionalCursorsAndCrossedCursorRefusal() async throws {
        let source = ScriptedPeopleSource()
        let surface = ActivitySurface(projects: PeopleHarness.projects, desk: SpyPeopleDesk())
        let (reads, scope) = PeopleHarness.reads(for: surface, source: source)

        await source.setJSON(PeopleHarness.activityJSON(next: "srv-next", previous: "srv-prev"))
        let page = try await reads.read("/v1/workspace/activity?text=review&limit=50", validator: "")
        let data = try PeopleHarness.bodyObject(page)
        let nextHandle = try XCTUnwrap(data["next_cursor"] as? String)
        let prevHandle = try XCTUnwrap(data["previous_cursor"] as? String)
        XCTAssertFalse(nextHandle.contains("srv-next"))
        XCTAssertFalse(prevHandle.contains("srv-prev"))

        await source.setJSON(PeopleHarness.activityJSON(next: nil, previous: nil))
        _ = try await reads.read("/v1/workspace/activity?text=review&limit=50&cursor=\(nextHandle)", validator: "")
        _ = try await reads.read("/v1/workspace/activity?text=review&limit=50&cursor=\(prevHandle)", validator: "")

        await PeopleHarness.rejectReads([
            "/v1/workspace/activity?text=other&limit=50&cursor=\(nextHandle)",
            "/v1/workspace/activity?project_id=\(alphaSel)&text=review&limit=50&cursor=\(nextHandle)",
            "/v1/workspace/activity?text=review&limit=25&cursor=\(prevHandle)",
            "/v1/workspace/activity?text=review&limit=50&cursor=srv-next",
        ], using: reads, source: source)
        let sentBefore = await source.fetchCount
        _ = scope.end("proj-alpha")
        surface.scope(to: [PeopleHarness.beta])
        do { _ = try await reads.read("/v1/workspace/activity?text=review&limit=50&cursor=\(nextHandle)", validator: ""); XCTFail("Revoked cursor") } catch {}
        let sentAfter = await source.fetchCount
        XCTAssertEqual(sentAfter, sentBefore)
    }

    private func marker(_ id: String, latest: Bool = true) throws -> PageValue {
        try PeopleHarness.value(#"{"project":"","isExact":false,"activity":{"project":"proj-alpha","id":"\#(id)","latest":\#(latest)}}"#)
    }

    func testPassiveHeadOnlyBecomesEligibleWhenShown() async throws {
        let desk = SpyPeopleDesk(), source = ScriptedPeopleSource()
        let surface = ActivitySurface(projects: PeopleHarness.projects, desk: desk)
        let (reads, scope) = PeopleHarness.reads(for: surface, source: source)
        let path = "/v1/workspace/activity?limit=50"
        func open(_ id: String) async throws {
            _ = try await PeopleHarness.ask("open_ticket", ["project_id": "proj-alpha", "task_id": id], on: surface, scope: scope)
        }
        await source.setJSON(PeopleHarness.activityJSON(next: "older"))
        let first = try await reads.read(path, validator: "")
        let cursor = try XCTUnwrap(PeopleHarness.bodyObject(first)["next_cursor"] as? String)
        XCTAssertNotNil(surface.kept(of: try marker("evt-1")))
        await source.setJSON(PeopleHarness.activityJSON(taskID: "old").replacingOccurrences(of: "evt-1", with: "evt-2"))
        _ = try await reads.read(path + "&cursor=\(cursor)", validator: "")
        XCTAssertEqual(surface.kept(of: try marker("evt-2", latest: false)), #"{"isExact":false,"project":""}"#)
        await source.setJSON(PeopleHarness.activityJSON(taskID: "new").replacingOccurrences(of: "evt-1", with: "evt-3"))
        _ = try await reads.read(path, validator: "")
        XCTAssertNil(surface.kept(of: try marker("forged")))
        try await open("old")
        do { try await open("new"); XCTFail() } catch is PageRefusal {}
        XCTAssertNotNil(surface.kept(of: try marker("evt-3")))
        try await open("new")
        do { try await open("old"); XCTFail() } catch is PageRefusal {}
        surface.scope(to: [PeopleHarness.alpha])
        do { try await open("new"); XCTFail() } catch is PageRefusal {}
        XCTAssertEqual(desk.openedTickets.map(\.1), [PageID("old"), PageID("new")])
    }

    func testHandoffsRevalidationRevocationClassesAndPlaceSanitization() async throws {
        let desk = SpyPeopleDesk(), source = ScriptedPeopleSource()
        let surface = ActivitySurface(projects: PeopleHarness.projects, desk: desk)
        await surface.prepare()
        let (reads, scope) = PeopleHarness.reads(for: surface, source: source)
        XCTAssertFalse(surface.capabilities.contains("native_sheet"))

        await source.setJSON(PeopleHarness.activityJSON(rowProject: "proj-alpha", taskID: nil))
        _ = try await reads.read("/v1/workspace/activity?limit=50", validator: "")
        XCTAssertNotNil(surface.kept(of: try marker("evt-1")))
        do { _ = try await PeopleHarness.ask("open_ticket", ["project_id": "proj-alpha", "task_id": "task-7"], on: surface, scope: scope); XCTFail("Row lacked task_id") } catch {}

        await source.setJSON(PeopleHarness.activityJSON(rowProject: "proj-alpha", taskID: "task-7"))
        _ = try await reads.read("/v1/workspace/activity?limit=50", validator: "")
        XCTAssertNotNil(surface.kept(of: try marker("evt-1")))
        _ = try await PeopleHarness.ask("open_project", ["project_id": "proj-alpha"], on: surface, scope: scope)
        _ = try await PeopleHarness.ask("open_ticket", ["project_id": "proj-alpha", "task_id": "task-7"], on: surface, scope: scope)
        XCTAssertEqual(desk.openedProjects, [PageID("proj-alpha")])
        XCTAssertEqual(desk.openedTickets.count, 1)

        // Unknown ops and stale host revalidation refuse.
        for (kind, fields) in [
            ("native_sheet", ["sheet": "send_note", "project_id": "proj-alpha"]),
            ("open_triage", ["project_id": "proj-alpha", "triage_id": "t1"]),
            ("open_ticket", ["project_id": "proj-beta", "task_id": "task-7"]),
        ] {
            do { _ = try await PeopleHarness.ask(kind, fields, on: surface, scope: scope); XCTFail(kind) } catch {}
        }
        desk.failRevalidation = true
        do { _ = try await PeopleHarness.ask("open_ticket", ["project_id": "proj-alpha", "task_id": "task-7"], on: surface, scope: scope); XCTFail("Revalidation failed") } catch {}
        desk.failRevalidation = false

        // Place note strips search, typed input, cursor, and reason.
        let rawPlace = try PeopleHarness.value(
            #"{"project":"proj-alpha","isExact":true,"search":"secret","typed":"secret","text":"secret","cursor":"c1","reason":"r1"}"#
        )
        let kept = try XCTUnwrap(surface.kept(of: rawPlace))
        XCTAssertEqual(kept, #"{"isExact":true,"project":"proj-alpha"}"#)

        // Mid-flight revocation during revalidation aborts handoff.
        desk.beforeRevalidate = { surface.scope(to: [PeopleHarness.beta]) }
        do { _ = try await PeopleHarness.ask("open_ticket", ["project_id": "proj-alpha", "task_id": "task-7"], on: surface, scope: scope); XCTFail("Revoked mid-flight") } catch {}
        XCTAssertEqual(desk.openedTickets.count, 1)
        XCTAssertEqual(desk.kept, [PageID("proj-beta")])

        XCTAssertEqual(surface.classes(of: PageChange(kind: "updated", family: "ticket", project: PageID("proj-beta"))), ["history", "tickets", "received"])
        XCTAssertEqual(surface.classes(of: PageChange(kind: "updated", family: "retention", project: PageID("proj-beta"))), ["history", "tickets", "received"])
        XCTAssertEqual(surface.classes(of: PageChange(kind: "updated", family: "backup", project: PageID("proj-beta"))), [])
        XCTAssertEqual(surface.classes(of: PageChange(kind: "updated", family: "media_round", project: PageID("proj-beta"))), [])
        surface.end()
        XCTAssertNil(surface.kept(of: rawPlace))
    }
}
