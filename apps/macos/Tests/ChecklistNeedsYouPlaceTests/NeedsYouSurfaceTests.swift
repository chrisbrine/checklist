import XCTest
@testable import ChecklistSharedNeedsYou
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

/// The app's side of the page, scripted. It writes down everything that it is asked.
@MainActor
final class ScriptedDesk: NeedsYouDesk {
    var presentation: String?
    var draft = #"{"fields":{}}"#
    var calls: [String] = []
    var offers: [(String, @MainActor () -> Void)] = []
    var beforeSelect: () async -> Void = {}

    func sheets() async -> Set<String> { ["media_receipts"] }
    func select(_ request: NeedsYouRequest) async throws {
        await beforeSelect()
        calls.append("select \(request.project.text)/\(request.id.text)")
        presentation = "shown-\(request.project.text)-\(request.id.text)"
    }
    func deselect() { calls.append("deselect"); presentation = nil }
    func edit(_ field: String, _ change: NeedsYouChange, from source: NeedsYouSource, seen: Int) -> NeedsYouReceipt? {
        calls.append("edit \(field) \(change) \(source.sequence) \(seen)")
        return .init(version: seen + 1, state: "held", reason: nil)
    }
    func file(_ action: NeedsYouFileAction, field: String, from source: NeedsYouSource, seen: Int) throws { calls.append("file \(action) \(field) \(seen)") }
    func look(at files: [NeedsYouFile]) throws { calls.append("look " + files.map { $0.attachment.text + ":" + $0.version }.joined(separator: " ")) }
    func openTicket(_ ticket: PageID, in project: PageID) { calls.append("ticket \(project.text)/\(ticket.text)") }
    func openProject(_ project: PageID) { calls.append("project \(project.text)") }
    func openSheet(_ name: String) { calls.append("sheet " + name) }
    func offer(_ title: String, _ action: @escaping @MainActor () -> Void) { offers.append((title, action)) }
}

@MainActor
final class NeedsYouSurfaceTests: XCTestCase {
    private let projects = [PageProject(id: "p", name: "First"), PageProject(id: "q", name: "Second")]
    private let view = UUID()
    private let desk = ScriptedDesk()
    private lazy var surface = NeedsYouSurface(projects: projects, desk: desk)
    private var number = 0

    private func shared(_ name: String) throws -> WatchValue {
        let root = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
        return try JSONDecoder().decode(WatchValue.self, from: Data(contentsOf: root.appending(path: "Shared/" + name)))
    }

    private func address(_ path: String) throws -> PageAddress { try PageAddress(path, route: NativeProjection.route(path, in: surface.routes)) }

    private func deliver(_ json: String, _ path: String) throws {
        try surface.delivered(PageValue(JSONDecoder().decode(WatchValue.self, from: Data(json.utf8))), for: address(path))
    }

    private func request(_ kind: String, _ fields: [String: String]) -> PageRequest {
        number += 1
        return PageRequest(kind: kind, fields: fields, view: view, number: number)
    }

    /// As the host does it: the rule, then what is answered at once, then the rest.
    @discardableResult
    private func ask(_ kind: String, _ fields: [String: String]) async throws -> [String: String] {
        let body = fields.merging(["view": "v", "version": "1", "number": "1", "operation": kind]) { $1 }
        _ = try DesktopRequest(body, view: "v", after: 0, rules: surface.requests)
        let request = request(kind, fields)
        if let reply = try surface.received(request) { return reply }
        return try await surface.perform(request)
    }

    private func assertRefused(_ kind: String, _ fields: [String: String], line: UInt = #line) async {
        let before = desk.calls
        do { _ = try await ask(kind, fields); XCTFail("\(kind) \(fields)", line: line) } catch {}
        XCTAssertEqual(desk.calls, before, line: line)
    }

    private func file(_ id: String, version: String = "2", kept: Bool = true) -> String {
        #"{"attachment_id":"\#(id)","task_id":"t","name":"\#(id)","version":"\#(version)","sha256":"\#(String(repeating: "3", count: 64))","kept":\#(kept)}"#
    }

    /// The page opened one request with a text, a choice, a file question and one target file.
    private func open() async throws {
        XCTAssertFalse(surface.capabilities.contains("media_receipts"), "The app was not asked yet")
        await surface.prepare()
        XCTAssertTrue(surface.capabilities.contains("media_receipts"))
        try deliver("""
            {"item":{"summary":{"id":"r","project_id":"p","task_id":"t"},"files":[\(file("now"))],
            "fields":[{"id":"words","kind":"text"},{"id":"pick","kind":"choice"},{"id":"upload","kind":"file"}]}}
            """, "/v1/projects/p1_70/requests/r?more=1")
        try await ask("request_selection", ["project_id": "p", "request_id": "r", "revision": "4", "form_revision": "2"])
        desk.calls = []
    }

    func testClassesHoldEveryClassOfTheSharedTableAndNothingOfOtherRecords() throws {
        let cases = try shared("live-classes.json")["cases"].array
        XCTAssertEqual(cases.count, 16)
        for one in cases {
            let kind = one["kind"].string ?? "", wanted = Set(one["classes"].array.compactMap(\.string))
            let given = surface.classes(of: .init(kind: "changed", family: kind, project: PageID("p")))
            XCTAssertTrue(wanted.isSubset(of: given), kind)
        }
        for quiet in ["attempt", "epic", "media_item", "media_review_type"] {
            XCTAssertEqual(surface.classes(of: .init(kind: "changed", family: quiet, project: PageID("p"))), [], quiet)
        }
        XCTAssertTrue(surface.classes(of: .init(kind: "new", family: "record_of_a_newer_server", project: PageID("p"))).contains("needs_you"))
    }

    func testEveryNameOfTheServerRecordsMayPassAndNoFolderOrProof() throws {
        let file = try shared("request-cases.json"), query = ProjectionQuery([], projectID: "p", scopeGeneration: "v")
        var replies = file["cases"].array.map { WatchValue.object(["schema_version": .integer(1), "item": $0["detail"]]) }
        replies += ["answers", "files", "recipients"].map { file["examples"][$0] }
        XCTAssertGreaterThan(replies.count, 10)
        for reply in replies {
            var projection = DesktopProjection(fields: surface.replyFields, cursorNames: surface.cursorNames)
            let data = try JSONEncoder().encode(["data": reply])
            XCTAssertEqual(try projection.project(data, query: query, owners: ["p".opaqueID], epoch: 0), reply)
        }
        for secret in ["working_directory", "direction_cursor", "requester_session_id", "message_id", "delivery_id", "reference_refs", "object_key",
                       "proof_id", "key"] {
            XCTAssertFalse(surface.replyFields.contains(secret), secret)
        }
    }

    func testOnlyTheSixReadsAndTheOneTicketFilter() throws {
        let root = "/v1/projects/p1_70/requests/r", tickets = "/v1/tickets?limit=50&filter=\(NeedsYouReads.ownTickets)&facets=none"
        for path in ["/v1/workspace?surface=requests&owner_inbox_status=open&limit=50", "/v1/workspace?surface=requests&project_id=p1_70&text=a%2Fb+c",
                     tickets, tickets + "&cursor=abc", root, root + "?more=1", root + "/answers?limit=50&cursor=abc",
                     root + "/files?kind=earlier_review&limit=50", root + "/recipients?answer=a%201&limit=50"] {
            XCTAssertNoThrow(try address(path), path)
        }
        for path in ["/v1/workspace?owner_inbox_status=open", "/v1/workspace?surface=overview", "/v1/workspace?surface=requests&owner_inbox_kind=media",
                     "/v1/tickets?limit=50", "/v1/tickets?filter=e30&facets=none", "/v1/tickets?filter=\(NeedsYouReads.ownTickets)", root + "?more=2",
                     root + "/files?limit=50", root + "/files?kind=other", root + "/recipients", root + "/context", "/v1/projects/p1_70/tickets/t",
                     "/v1/projects/p1_70/messages/m/deliveries", "/v1/queries/storage_status", "/v1/commands/human_request_answer"] {
            XCTAssertThrowsError(try address(path), path)
        }
    }

    func testAReplyMustNameWhatWasAsked() throws {
        let root = "/v1/projects/p1_70/requests/r"
        for (json, path) in [
            (#"{"item":{"summary":{"id":"other","project_id":"p"}}}"#, root), (#"{"item":{"summary":{"id":"r","project_id":"q"}}}"#, root),
            (#"{"project_id":"p","parent_id":"other","rows":[]}"#, root + "/answers"),
            (#"{"project_id":"p","parent_id":"r","kind":"submitted","rows":[]}"#, root + "/files?kind=earlier_request"),
            (#"{"project_id":"p","parent_id":"r","request_id":"r","answer_id":"a","rows":[]}"#, root + "/recipients?answer=b"),
            (#"{"project_id":"p","parent_id":"r","request_id":"s","answer_id":"b","rows":[]}"#, root + "/recipients?answer=b&cursor=abc"),
        ] { XCTAssertThrowsError(try deliver(json, path), json) }
        XCTAssertNoThrow(try deliver(#"{"project_id":"p","parent_id":"r","request_id":"r","answer_id":"b","rows":[]}"#, root + "/recipients?answer=b"))
    }

    func testAnEditReachesTheDeskWithTheNumbersOfTheHost() async throws {
        try await open()
        let words = try await ask("draft_edit", ["presentation": "shown-p-r", "field_id": "words", "seen": "3", "value": "{\"option_ids\":[]}"])
        XCTAssertEqual(words, ["version": "4", "state": "held"])
        XCTAssertEqual(surface.requests.filter(\.value.immediate).keys.sorted(), ["draft_edit"], "Only text is answered before the next key")
        try await ask("draft_edit", ["presentation": "shown-p-r", "field_id": "pick", "seen": "0", "value": #"{"option_ids":["b","a"]}"#])
        try await ask("draft_edit", ["presentation": "shown-p-r", "field_id": "pick", "seen": "1", "value": #"{"custom_text":"é"}"#])
        XCTAssertEqual(desk.calls, ["edit words text(\"{\\\"option_ids\\\":[]}\") 2 3", "edit pick options([\"b\", \"a\"]) 3 0", "edit pick text(\"é\") 4 1"])
    }

    func testEveryKindIsRefusedForAForeignOldOrUnknownThing() async throws {
        await assertRefused("choose_file", ["presentation": "", "field_id": "upload", "files_seen": "0"])
        await assertRefused("look", ["presentation": "", "list": "target", "file": "0"])
        await assertRefused("draft_edit", ["presentation": "", "field_id": "words", "seen": "0", "value": "x"])
        await assertRefused("request_selection", ["project_id": "p", "request_id": "r", "revision": "4", "form_revision": "2"])
        try await open()
        let now = "shown-p-r", good = ["presentation": now, "field_id": "words", "seen": "0", "value": "x"]
        for change in [["presentation": "shown-p-old"], ["field_id": "foreign"], ["seen": "-1"], ["seen": "01"], ["method": "sign"], ["field_id": "upload"],
                       ["value": String(repeating: "x", count: 65_537)], ["field_id": "pick"], ["field_id": "pick", "value": #"{"option_ids":[1]}"#],
                       ["field_id": "pick", "value": #"{"option_ids":[],"custom_text":""}"#]] {
            await assertRefused("draft_edit", good.merging(change) { $1 })
        }
        for (kind, fields) in [
            ("request_selection", ["project_id": "p", "request_id": "other", "revision": "4", "form_revision": "2"]),
            ("request_selection", ["project_id": "q", "request_id": "r", "revision": "4", "form_revision": "2"]),
            ("look", ["presentation": now, "list": "target", "file": "1"]), ("look", ["presentation": now, "list": "submitted", "file": "0"]),
            ("look", ["presentation": "old", "list": "target", "file": "0"]), ("compare", ["presentation": now, "list": "target", "file": "0"]),
            ("remove_file", ["presentation": now, "field_id": "upload", "files_seen": "0"]),
            ("check_file", ["presentation": now, "field_id": "upload", "files_seen": "x", "file": "0"]),
            ("open_ticket", ["project_id": "p", "task_id": "foreign"]), ("open_ticket", ["project_id": "q", "task_id": "t"]),
            ("open_project", ["project_id": "elsewhere"]), ("native_sheet", ["sheet": "approval"]), ("native_sheet", ["sheet": "settings"]),
            ("human_request_answer", ["project_id": "p"]), ("snooze", [:]),
        ] { await assertRefused(kind, fields) }
    }

    func testFilesLooksAndLinksAreResolvedFromTheReplies() async throws {
        try await open()
        let page = #"{"project_id":"p","parent_id":"r","kind":"earlier_request","rows":[\#(file("old", version: "1")),\#(file("gone", kept: false))]}"#
        let more = #"{"project_id":"p","parent_id":"r","kind":"earlier_request","rows":[\#(file("older", version: "9"))]}"#
        try deliver(page, "/v1/projects/p1_70/requests/r/files?kind=earlier_request")
        try deliver(more, "/v1/projects/p1_70/requests/r/files?kind=earlier_request&cursor=abc")
        let at = ["presentation": "shown-p-r"], file = at.merging(["field_id": "upload", "files_seen": "4"]) { $1 }
        try await ask("look", at.merging(["list": "target", "file": "0"]) { $1 })
        try await ask("compare", at.merging(["list": "earlier_request", "file": "2"]) { $1 })
        await assertRefused("look", at.merging(["list": "earlier_request", "file": "1"]) { $1 })
        try await ask("choose_file", file)
        try await ask("choose_file", file.merging(["file": "1"]) { $1 })
        try await ask("remove_file", file.merging(["file": "0"]) { $1 })
        try await ask("open_ticket", ["project_id": "p", "task_id": "t"])
        try await ask("open_project", ["project_id": "q"])
        try await ask("native_sheet", ["sheet": "media_receipts"])
        XCTAssertEqual(desk.calls, ["look now:2", "look now:2 older:9", "file choose(nil) upload 4", "file choose(Optional(1)) upload 4",
                                    "file remove(0) upload 4", "ticket p/t", "project q", "sheet media_receipts"])
    }

    /// Without an event that the app saw, each of these becomes a button of the app and does nothing by itself.
    func testVoiceOverGetsTheSameActionAsANativeButton() async throws {
        try await open()
        let pressed = surface.requests.filter(\.value.press).keys.sorted()
        XCTAssertEqual(pressed, ["check_file", "choose_file", "compare", "look", "native_sheet", "open_project", "open_ticket", "remove_file"])
        let file = ["presentation": "shown-p-r", "field_id": "upload", "files_seen": "0", "file": "0"]
        let look = ["presentation": "shown-p-r", "list": "target", "file": "0"]
        for (kind, fields) in [("check_file", file), ("choose_file", file), ("look", look), ("remove_file", file), ("native_sheet", ["sheet": "media_receipts"]),
                               ("open_project", ["project_id": "p"]), ("open_ticket", ["project_id": "p", "task_id": "t"])] {
            surface.offer(request(kind, fields))
        }
        surface.offer(request("look", ["presentation": "old", "list": "target", "file": "0"]))
        surface.offer(request("open_project", ["project_id": "elsewhere"]))
        XCTAssertTrue(desk.calls.isEmpty)
        XCTAssertEqual(desk.offers.count, 7)
        desk.offers.forEach { $0.1() }
        XCTAssertEqual(desk.calls.count, 7)
    }

    func testANewerSelectionWinsAndARevokedProjectClearsTheStrip() async throws {
        try await open()
        try deliver(#"{"rows":[{"id":"r2","project_id":"q","task_id":null}]}"#, "/v1/workspace?surface=requests")
        let late = request("request_selection", ["project_id": "p", "request_id": "r", "revision": "4", "form_revision": "2"])
        let next = request("request_selection", ["project_id": "q", "request_id": "r2", "revision": "1", "form_revision": "1"])
        _ = try surface.received(late)
        _ = try surface.received(next)
        do { _ = try await surface.perform(late); XCTFail("The older selection answered") } catch {}
        let shown = try await surface.perform(next)
        XCTAssertEqual(shown["presentation"], "shown-q-r2")
        surface.scope(to: [projects[0]])
        XCTAssertEqual(desk.calls.last, "deselect")
        XCTAssertNil(desk.presentation)
        await assertRefused("request_selection", ["project_id": "q", "request_id": "r2", "revision": "1", "form_revision": "1"])
        await assertRefused("open_project", ["project_id": "q"])
    }

    func testANoteAboutThePlaceNeverHoldsWords() async throws {
        try await open()
        func keeps(_ json: String) throws -> Bool { try surface.keeps(PageValue(JSONDecoder().decode(WatchValue.self, from: Data(json.utf8)))) }
        let anchors = #"[{"item":"request:[\"p\",\"r\"]","top":4}]"#
        XCTAssertTrue(try keeps(#"{"segment":"requests","status":"open","project":"","request":{"project":"p","id":"r"},"isOpen":true,"anchors":\#(anchors)}"#))
        XCTAssertTrue(try keeps(#"{"segment":"tickets","status":"all","project":"","request":null,"isOpen":false}"#))
        for bad in [#"{"segment":"requests","text":"secret plan"}"#, #"{"request":{"project":"p","id":"foreign"}}"#, #"{"anchors":[{"item":"a","words":"x"}]}"#] {
            XCTAssertFalse(try keeps(bad), bad)
        }
    }
}
