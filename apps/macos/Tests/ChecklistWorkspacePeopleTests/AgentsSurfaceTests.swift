import ChecklistWorkspacePeople
import Foundation
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class AgentsSurfaceTests: AgentCase {
    private var reads: DesktopReads { context.0 }
    private var scope: PageScope { context.1 }
    private let alphaSel = PeopleHarness.alpha.selector
    private let betaSel = PeopleHarness.beta.selector

    func testClosedRoutesAndQueryAllowlist() throws {
        let allowed = [
            "/v1/agents/roster?view=work&include_quiet=true&limit=50",
            "/v1/agents/roster?project_id=\(alphaSel)&limit=1&cursor=abc",
            "/v1/agents?project_id=\(alphaSel)&machine_id=machine-1&include_ended=false&view=work&limit=25",
            "/v1/agents/session-1/received?project_id=\(alphaSel)&limit=50",
            "/v1/agents/session-1/received?project_id=\(alphaSel)&message_id=msg-1",
        ]
        for path in allowed { XCTAssertNoThrow(try NativeProjection.route(path, in: surface.routes), path) }
        let refused = [
            "/v1/workspace/activity", "/v1/workspace/overview", "/v1/projects/\(alphaSel)", "/v1/commands/message_send",
            "/v1/agents/roster?project_id=proj-alpha",
            "/v1/agents/roster?limit=0", "/v1/agents/roster?limit=51", "/v1/agents/roster?view=admin",
            "/v1/agents/roster?limit=1&limit=2",
            "/v1/agents/session-1/received?limit=50",
            "/v1/agents/session-1/received?project_id=\(alphaSel)&message_id=msg-1&limit=50",
            "/v1/agents/session-1/received?project_id=\(alphaSel)&message_id=msg-1&cursor=abc",
        ]
        for path in refused { XCTAssertThrowsError(try NativeProjection.route(path, in: surface.routes), path) }
    }

    func testClosedFieldsForeignRowsAndPlainTextMessageGating() async throws {
        try await load("/roster?view=work&limit=50", PeopleHarness.rosterJSON())
        try await load("/session-1/received?project_id=\(alphaSel)&limit=50", PeopleHarness.receivedJSON())

        // Plain-text read succeeds for delivered message_id and refuses forged/cross-session message_id before transport.
        await source.setText("Exact plain text\n<script>no</script>")
        let plain = try await reads.read("/v1/agents/session-1/received?project_id=\(alphaSel)&message_id=msg-1", validator: "")
        XCTAssertEqual(plain["body"] as? String, "Exact plain text\n<script>no</script>")
        XCTAssertEqual(plain["type"] as? String, "text/plain; charset=utf-8")
        let beforeText = await source.textCount
        for bad in [
            "/v1/agents/session-1/received?project_id=\(alphaSel)&message_id=forged-msg",
            "/v1/agents/session-other/received?project_id=\(alphaSel)&message_id=msg-1",
            "/v1/agents/session-1/received?project_id=\(betaSel)&message_id=msg-1",
        ] {
            do { _ = try await reads.read(bad, validator: ""); XCTFail(bad) } catch {}
        }
        let afterText = await source.textCount
        XCTAssertEqual(afterText, beforeText, "Forged message_id must refuse before transport")

        // An unknown field and a bare key are left out. The rest of the answer arrives.
        let unlisted = [
            #"{"schema_version":1,"project_id":null,"parent_id":null,"rows":[{"project_id":"proj-alpha","id":"m2","label":"Bad","session_count":"0","working_directory":"/secret"}],"has_more":false,"next_cursor":null}"#,
            #"{"schema_version":1,"project_id":null,"parent_id":null,"rows":[{"project_id":"proj-alpha","id":"m2","label":"Bad","session_count":"0","key":"leak"}],"has_more":false,"next_cursor":null}"#,
            // Right for a session, a note and a page, and not for a computer.
            #"{"schema_version":1,"project_id":null,"parent_id":null,"rows":[{"project_id":"proj-alpha","id":"m2","label":"Good","session_count":"0","lifecycle":"active","sender":"private","rows":[]}],"has_more":false,"next_cursor":null}"#,
        ]
        for more in unlisted {
            await source.setJSON(more)
            let reply = try await reads.read("/v1/agents/roster?view=work&limit=50", validator: "")
            let row = try XCTUnwrap((PeopleHarness.bodyObject(reply)["rows"] as? [[String: Any]])?.first)
            XCTAssertEqual(Set(row.keys), ["project_id", "id", "label", "session_count"])
        }

        // A foreign project row and a mismatched parent_id are refused whole.
        await source.setJSON(PeopleHarness.rosterJSON(project: "proj-foreign"))
        do { _ = try await reads.read("/v1/agents/roster?view=work&limit=50", validator: ""); XCTFail("Accepted a foreign row") } catch {}
        await source.setJSON(PeopleHarness.receivedJSON(project: "proj-alpha", session: "wrong-session"))
        do { _ = try await reads.read("/v1/agents/session-1/received?project_id=\(alphaSel)&limit=50", validator: ""); XCTFail("Wrong parent_id") } catch {}
    }

    func testCursorMaskingAndCrossedCursorRefusal() async throws {
        let first = try await load("/roster?view=work&limit=50", PeopleHarness.rosterJSON(nextCursor: "secret-roster-cursor"))
        let handle = try XCTUnwrap(PeopleHarness.bodyObject(first)["next_cursor"] as? String)
        XCTAssertFalse(handle.contains("secret-roster-cursor"))

        // Same route and query continues cleanly.
        try await load("/roster?view=work&limit=50&cursor=\(handle)", PeopleHarness.rosterJSON(nextCursor: nil))

        // Crossed route, scope, query flag, raw service cursor, or post-revocation cursor are refused before transport.
        await PeopleHarness.rejectReads([
            "/v1/agents?view=work&limit=50&cursor=\(handle)",
            "/v1/agents/roster?project_id=\(alphaSel)&view=work&limit=50&cursor=\(handle)",
            "/v1/agents/roster?view=work&include_quiet=true&limit=50&cursor=\(handle)",
            "/v1/agents/roster?view=work&limit=50&cursor=secret-roster-cursor",
        ], using: reads, source: source)
        let sentBefore = await source.fetchCount
        _ = scope.end("proj-alpha")
        surface.scope(to: [PeopleHarness.beta])
        do { _ = try await reads.read("/v1/agents/roster?view=work&limit=50&cursor=\(handle)", validator: ""); XCTFail("Post-revocation cursor") } catch {}
        let sentAfter = await source.fetchCount
        XCTAssertEqual(sentAfter, sentBefore, "Crossed and revoked cursors must never hit transport")
    }

    func testMultiProjectScopeLimitRevocationClassesAndPlaceSanitization() async throws {
        let many = (0..<PageScope.limit).map { PageProject(id: "p\($0)", name: "Project \($0)") }
        XCTAssertEqual(PageScope(many).projects.count, 2_048)
        XCTAssertTrue(PageScope(many + [PeopleHarness.alpha]).projects.isEmpty)

        await surface.prepare()
        let first = try await load("/roster?view=work&limit=50", PeopleHarness.rosterJSON(project: "proj-alpha", nextCursor: "next"))
        let cursor = try XCTUnwrap(PeopleHarness.bodyObject(first)["next_cursor"] as? String)
        try await load("/roster?view=work&limit=50&cursor=\(cursor)", PeopleHarness.rosterJSON(project: "proj-beta"))
        try await load("/session-1/received?project_id=\(alphaSel)&limit=50", PeopleHarness.receivedJSON(project: "proj-alpha"))

        // Place note keeps verified session/anchor and strips search/draft/message/foreign data.
        let rawPlace = try PeopleHarness.value(
            #"{"project":"proj-alpha","isQuiet":true,"search":"secret","draft":"private","session":{"project":"proj-alpha","id":"session-1"},"anchors":[{"item":"session:[\"proj-alpha\",\"session-1\"]","top":20},{"item":"session:[\"proj-alpha\",\"forged\"]","top":10}]}"#
        )
        let kept = try XCTUnwrap(surface.kept(of: rawPlace))
        XCTAssertTrue(kept.contains(#""project":"proj-alpha""#))
        XCTAssertTrue(kept.contains(#""id":"session-1""#))
        XCTAssertFalse(kept.contains("secret"))
        XCTAssertFalse(kept.contains("private"))
        XCTAssertFalse(kept.contains("forged"))

        // Revoking Alpha immediately purges Alpha records while preserving Beta.
        _ = scope.end("proj-alpha")
        surface.scope(to: [PeopleHarness.beta])
        XCTAssertEqual(desk.kept, [PageID("proj-beta")])
        do { _ = try await PeopleHarness.ask("open_ticket", ["project_id": "proj-alpha", "task_id": "task-7"], on: surface, scope: scope); XCTFail("Revoked alpha ticket") } catch {}
        _ = try await PeopleHarness.ask("open_ticket", ["project_id": "proj-beta", "task_id": "task-7"], on: surface, scope: scope)
        XCTAssertEqual(desk.openedTickets.map { $0.0.text + "/" + $0.1.text }, ["proj-beta/task-7"])

        // SSE classes and end() cleanup.
        XCTAssertTrue(surface.classes(of: PageChange(kind: "updated", family: "triage", project: PageID("proj-beta"))).contains("agents"))
        XCTAssertTrue(surface.classes(of: PageChange(kind: "updated", family: "delivery", project: PageID("proj-beta"))).contains("received"))
        XCTAssertEqual(surface.classes(of: PageChange(kind: "updated", family: "backup", project: PageID("proj-beta"))), [])
        XCTAssertEqual(surface.classes(of: PageChange(kind: "updated", family: "media_item", project: PageID("proj-beta"))), [])

        surface.end()
        XCTAssertTrue(desk.kept.isEmpty)
        XCTAssertNil(surface.kept(of: rawPlace))
        do { _ = try await PeopleHarness.ask("open_project", ["project_id": "proj-beta"], on: surface, scope: scope); XCTFail("Open after end") } catch {}
    }
}
