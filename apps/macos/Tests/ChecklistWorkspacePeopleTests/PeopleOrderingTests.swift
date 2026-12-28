import ChecklistWorkspacePeople
import Foundation
import XCTest
@testable import ChecklistSharedWeb

final class PeopleOrderingTests: AgentCase {
    private func checkReply(_ session: String, allowed: Bool, row: Int? = nil, in owner: PageProject = PeopleHarness.alpha) async throws {
        let ticket = row.map { "t\($0)" } ?? "task-8", message = row.map { "m\($0)" } ?? "msg-1"
        let fields = ["sheet": "send_note", "project_id": owner.id, "session_id": session, "task_id": ticket]
        let path = "/v1/agents/\(session)/received?project_id=\(owner.selector)&message_id=\(message)"
        do { _ = try await context.0.read(path, validator: ""); XCTAssertTrue(allowed) } catch { XCTAssertFalse(allowed) }
        try await ask(fields, allowed: allowed)
        if allowed {
            XCTAssertEqual(desk.checkedNotes.last?.session, PageID(session))
            XCTAssertEqual(desk.openedComposers.last?.ticket, PageID(ticket))
        }
    }
    private func begin(_ path: String) throws -> PageAddress {
        let request = try address(path)
        XCTAssertTrue(surface.accepts(request))
        return request
    }
    private func first(_ path: String, _ page: String) async throws -> String {
        let paged = page.replacingOccurrences(of: #""has_more":false,"next_cursor":null"#, with: #""has_more":true,"next_cursor":"next""#)
        let result = try await load(path, paged)
        return path + "&cursor=" + (try XCTUnwrap(PeopleHarness.bodyObject(result)["next_cursor"] as? String))
    }
    func testLateReceivedFirstAndContinuationCannotReplaceSelection() async throws {
        try await prepare(PeopleHarness.rosterJSON().replacingOccurrences(of: "ended", with: "active"))
        let path = "/session-1/received?\(project)", body = PeopleHarness.receivedJSON()
        let next = try await first(path, body)
        for target in [next, path] {
            let late = try begin(target)
            try await load("/session-u/received?\(project)", PeopleHarness.receivedJSON(session: "session-u"))
            XCTAssertThrowsError(try surface.delivered(PeopleHarness.value(body), for: late))
            try await checkReply("session-u", allowed: true)
            try await checkReply("session-1", allowed: false)
        }
        XCTAssertEqual(desk.checkedNotes.count, 2)
    }

    private let list = "?project_id=\(PeopleHarness.alpha.selector)&machine_id=m&view=work"
    private func page(_ range: ClosedRange<Int>, preview: Int? = nil) -> String {
        let rows = range.map { n in
            #"{"id":"s\#(n)","project_id":"proj-alpha","machine_id":"m","label":"S","provider":"codex","lifecycle":"active","role":"worker","observation":"observed","work":[{"kind":"ticket","project_id":"proj-alpha","id":"t\#(n)","key":"A-\#(n)","title":"T","state":"active","role":"implementer"}]}"#
        }.joined(separator: ",")
        let body = preview.map { #"{"id":"m","project_id":"proj-alpha","label":"M","session_count":"\#($0)","sessions":[\#(rows)]}"# } ?? rows
        let owner = preview == nil ? #""proj-alpha""# : "null"
        return #"{"schema_version":1,"project_id":\#(owner),"parent_id":null,"rows":[\#(body)],"has_more":false,"next_cursor":null}"#
    }
    func testPartialRosterAndExpandedSessionsInEitherOrder() async throws {
        let roster = page(1...12, preview: 13), fields = ["project_id": "proj-alpha", "session_id": "s13"]
        await surface.prepare()
        try await load("/roster", roster)
        for rosterLast in [true, false] {
            if !rosterLast { try await load("/roster", roster) }
            try await load(list, page(1...13))
            try await load("/s13/received?\(project)", PeopleHarness.receivedJSON(session: "s13"))
            if rosterLast { try await load("/roster", roster) }
            try await checkReply("s13", allowed: true)
            try await ask(fields, "open_work")
            if rosterLast { try await load(list, page(1...12)) } else { surface.scope(to: [PeopleHarness.beta]) }
            try await checkReply("s13", allowed: false)
            try await ask(fields, "open_work", allowed: false)
        }
    }

    func testInsertionPushesSelectionBeyondFirstPageThroughTimeoutAndRetry() async throws {
        let path = "/s50/received?\(project)", notes = PeopleHarness.receivedJSON(session: "s50")
        let send = ["sheet": "send_note", "session_id": "s50", "project_id": "proj-alpha"]
        await surface.prepare()
        try await load("/roster", page(1...12, preview: 50))
        try await load(list, page(1...50))
        try await load(path, notes)
        try await load("/roster", page(0...11, preview: 51))
        try await load(path, notes)
        let failed = try await first(list, page(0...49))
        await source.failRead()
        do { _ = try await context.0.read("/v1/agents" + failed, validator: ""); XCTFail() }
        catch let error as URLError { XCTAssertEqual(error.code, .timedOut) }
        try await checkReply("s50", allowed: true)
        try await ask(send)
        let delayed = try begin(path)
        let tail = try await first(list, page(0...49))
        try await load(tail, page(50...50))
        try surface.delivered(PeopleHarness.value(notes), for: delayed)
        try await checkReply("s50", allowed: true)
        try await ask(send)
        let revoked = try begin(path)
        surface.scope(to: [PeopleHarness.beta])
        XCTAssertThrowsError(try surface.delivered(PeopleHarness.value(notes), for: revoked))
        try await checkReply("s50", allowed: false)
        try await ask(send, allowed: false)
    }

    func testPagedSessionsKeepReceivedBeforeAndAfterContinuation() async throws {
        let roster = page(1...12, preview: 51), path = "/s51/received?\(project)", notes = PeopleHarness.receivedJSON(session: "s51")
        await surface.prepare()
        try await load("/roster", roster)
        let next = try await first(list, page(1...50))
        try await load(next, page(51...51))
        try await load(path, notes)
        let old = try begin(path)
        _ = context.1.end("proj-beta")
        surface.scope(to: [PeopleHarness.alpha])
        XCTAssertThrowsError(try surface.delivered(PeopleHarness.value(notes), for: old))
        for early in [true, false] {
            let pending = try begin(path)
            if early { try surface.delivered(PeopleHarness.value(notes), for: pending) }
            let tail = try await first(list, page(1...50))
            try await load("/roster", roster)
            try await checkReply("s51", allowed: true)
            try await load(tail, page(51...51))
            if !early { try surface.delivered(PeopleHarness.value(notes), for: pending) }
            try await checkReply("s51", allowed: true)
        }
        let removed = try begin(path)
        try await load(list, page(1...50))
        XCTAssertThrowsError(try surface.delivered(PeopleHarness.value(notes), for: removed))
        try await checkReply("s51", allowed: false)
    }

    private var notesPath: String { "/session-1/received?\(project)" }
    private func notes(_ ids: [Int]) -> String {
        let rows = ids.map { n in
            let preview = n == 51 ? String(repeating: "A", count: 2048) : "Short"
            return #"{"id":"d\#(n)","project_id":"proj-alpha","session_id":"session-1","message_id":"m\#(n)","task_id":"t\#(n)","status_category":"active","sender":"You","origin":"human_ui","kind":"note","created_at":"now","text_preview":"\#(preview)","truncated":\#(n == 51),"delivery_state":"queued"}"#
        }.joined(separator: ",")
        return #"{"schema_version":1,"project_id":"proj-alpha","parent_id":"session-1","rows":[\#(rows)],"has_more":false,"next_cursor":null}"#
    }
    private func shown(_ path: String, first: String, session: String = "session-1") throws {
        let fields = ["project_id": "proj-alpha", "session_id": session, "first_delivery_id": first,
                      "next_cursor": try XCTUnwrap(path.components(separatedBy: "&cursor=").last)]
        if try surface.received(PageRequest(kind: "received_shown", fields: fields, view: UUID(), number: 1)) == nil { XCTFail() }
    }
    func testPagedNotesSurviveFailedRefreshUntilRemoval() async throws {
        try await prepare()
        let head = notes(Array(1...50)), next = try await first(notesPath, head)
        try shown(next, first: "d1")
        try await load(next, notes([51]))
        surface.scope(to: [PeopleHarness.alpha])
        let retry = try await first(notesPath, head)
        do { try await load(retry, "{}"); XCTFail() } catch {}
        try await checkReply("session-1", allowed: true, row: 51)
        try await load(notesPath, head)
        try await checkReply("session-1", allowed: false, row: 51)
    }

    func testReceivedWaitsForVisibleRowsAndRecoversAtOnePage() async throws {
        try await prepare()
        try await load(notesPath, notes(Array(1...50)))
        let failed = try await first(notesPath, notes(Array(0...49)))
        await source.failRead()
        do { _ = try await context.0.read("/v1/agents" + failed, validator: ""); XCTFail() }
        catch let error as URLError { XCTAssertEqual(error.code, .timedOut) }
        XCTAssertThrowsError(try shown(failed, first: "d0"))
        try await checkReply("session-1", allowed: true, row: 50)
        try await checkReply("session-1", allowed: false, row: 0)
        for _ in 0..<2 {
            let retry = try await first(notesPath, notes([51] + Array(0...48)))
            XCTAssertThrowsError(try shown(retry + "x", first: "d51"))
            XCTAssertThrowsError(try shown(retry, first: "d0"))
            XCTAssertThrowsError(try shown(retry, first: "d51", session: "session-u"))
            try shown(retry, first: "d51")
            XCTAssertThrowsError(try shown(retry, first: "d51"))
            try await checkReply("session-1", allowed: true, row: 51)
            try await checkReply("session-1", allowed: false, row: 50)
        }
        let stale = try await first(notesPath, notes([52]))
        surface.scope(to: [PeopleHarness.beta])
        XCTAssertThrowsError(try shown(stale, first: "d52"))
    }

    func testSupersededRosterCannotReplaceOtherProjectWithSameIDs() async throws {
        await surface.prepare()
        let alpha = try begin("/roster?\(project)"), beta = PeopleHarness.beta
        func roster(_ id: String) -> String {
            PeopleHarness.rosterJSON(project: id).replacingOccurrences(of: #""project_id":null"#, with: #""project_id":"\#(id)""#)
        }
        try await load("/roster?project_id=\(beta.selector)", roster(beta.id))
        try await load("/session-1/received?project_id=\(beta.selector)", PeopleHarness.receivedJSON(project: beta.id))
        XCTAssertThrowsError(try surface.delivered(PeopleHarness.value(roster("proj-alpha")), for: alpha))
        try await checkReply("session-1", allowed: true, in: beta)
        try await ask(["project_id": beta.id, "session_id": "session-1"], "open_work")
    }

    func testEarlierPreviewCannotOverwriteNewerSessionWork() async throws {
        let stale = page(1...1, preview: 2).replacingOccurrences(of: "t1", with: "stale")
        try await load("/roster", stale)
        let preview = try begin("/roster")
        try await load(list, page(1...2))
        try surface.delivered(PeopleHarness.value(stale), for: preview)
        try await ask(["project_id": "proj-alpha", "task_id": "t1"], "open_ticket")
        try await ask(["project_id": "proj-alpha", "task_id": "stale"], "open_ticket", allowed: false)
    }
}
