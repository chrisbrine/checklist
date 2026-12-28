import ChecklistWorkspacePeople
import Foundation
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class PeopleOrderingTests: XCTestCase {
    private let desk = SpyPeopleDesk(), source = ScriptedPeopleSource()
    private lazy var surface = AgentsSurface(projects: PeopleHarness.projects, desk: desk)
    private lazy var context = PeopleHarness.reads(for: surface, source: source)
    private let project = "project_id=\(PeopleHarness.alpha.selector)"

    @discardableResult private func load(_ path: String, _ data: String) async throws -> Wire {
        await source.setJSON(data)
        return try await context.0.read("/v1/agents" + path, validator: "")
    }

    private func checkReply(_ session: String, allowed: Bool) async throws {
        let fields = ["sheet": "send_note", "project_id": "proj-alpha", "session_id": session, "task_id": "task-8"]
        let path = "/v1/agents/\(session)/received?\(project)&message_id=msg-1"
        do { _ = try await context.0.read(path, validator: ""); XCTAssertTrue(allowed) } catch { XCTAssertFalse(allowed) }
        do {
            _ = try await PeopleHarness.ask("native_sheet", fields, on: surface, scope: context.1)
            XCTAssertTrue(allowed)
            XCTAssertEqual(desk.checkedNotes.last?.session, PageID(session))
            XCTAssertEqual(desk.openedComposers.last?.ticket, PageID("task-8"))
        } catch is PageRefusal { XCTAssertFalse(allowed) }
    }

    func testLateReceivedFirstAndContinuationCannotReplaceSelection() async throws {
        await surface.prepare()
        try await load("/roster", PeopleHarness.rosterJSON().replacingOccurrences(of: "ended", with: "active"))
        let first = "/session-1/received?\(project)", body = PeopleHarness.receivedJSON()
        let paged = body.replacingOccurrences(of: #""has_more":false,"next_cursor":null"#, with: #""has_more":true,"next_cursor":"next""#)
        let page = try await load(first, paged)
        let cursor = try XCTUnwrap(PeopleHarness.bodyObject(page)["next_cursor"] as? String)
        for suffix in ["&cursor=\(cursor)", ""] {
            let path = "/v1/agents" + first + suffix
            let late = PageAddress(path, route: try NativeProjection.route(path, in: surface.routes))
            XCTAssertTrue(surface.accepts(late))
            try await load("/session-u/received?\(project)", PeopleHarness.receivedJSON(session: "session-u"))
            XCTAssertThrowsError(try surface.delivered(PeopleHarness.value(body), for: late))
            try await checkReply("session-u", allowed: true)
            try await checkReply("session-1", allowed: false)
        }
        XCTAssertEqual(desk.checkedNotes.count, 2)
    }

    func testPartialRosterAndExpandedSessionsInEitherOrder() async throws {
        let rows = (1...13).map { n in
            #"{"id":"s\#(n)","project_id":"proj-alpha","machine_id":"m","label":"S","provider":"codex","lifecycle":"active","role":"worker","observation":"observed","work":[{"kind":"ticket","project_id":"proj-alpha","id":"t\#(n)","key":"A-\#(n)","title":"T","state":"active","role":"implementer"}]}"#
        }
        let preview = #"{"id":"m","project_id":"proj-alpha","label":"M","session_count":"13","sessions":[\#(rows.prefix(12).joined(separator: ","))]}"#
        func page(_ contents: String, project: String = #""proj-alpha""#) -> String {
            #"{"schema_version":1,"project_id":\#(project),"parent_id":null,"rows":[\#(contents)],"has_more":false,"next_cursor":null}"#
        }
        let list = "?\(project)&machine_id=m&view=work", roster = page(preview, project: "null")
        let fields = ["project_id": "proj-alpha", "session_id": "s13"]
        await surface.prepare()
        try await load("/roster?view=work", roster)
        for rosterLast in [true, false] {
            if !rosterLast { try await load("/roster?view=work", roster) }
            try await load(list, page(rows.joined(separator: ",")))
            try await load("/s13/received?\(project)", PeopleHarness.receivedJSON(session: "s13"))
            if rosterLast { try await load("/roster?view=work", roster) }
            try await checkReply("s13", allowed: true)
            _ = try await PeopleHarness.ask("open_work", fields, on: surface, scope: context.1)
            if rosterLast { try await load(list, page(rows.prefix(12).joined(separator: ","))) }
            else { surface.scope(to: [PeopleHarness.beta]) }
            try await checkReply("s13", allowed: false)
            do { _ = try await PeopleHarness.ask("open_work", fields, on: surface, scope: context.1); XCTFail() } catch is PageRefusal {}
        }
        XCTAssertEqual(desk.openedWork.count, 2)
    }
}
