import ChecklistOwner
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistDetailFeatures

final class P1DetailFeatureTests: XCTestCase {
    func testRichFallbackRequiresExactBytesAndRejectsMalformedTable() throws {
        let composed = "Café"
        let decomposed = "Cafe\u{301}"
        let block: WatchValue = .object([
            "block_id": .string("a"), "type": .string("table"), "fallback": .string(composed),
            "columns": .array([.object(["id": .string("count"), "label": .string("N")])]),
            "rows": .array([.array([.string("2")])]),
        ])
        let envelope: WatchValue = .object(["schema_version": .integer(1), "blocks": .array([block])])
        XCTAssertEqual(DetailRichContent(envelope, text: composed, digest: nil).blocks.count, 1)
        XCTAssertTrue(DetailRichContent(envelope, text: decomposed, digest: nil).blocks.isEmpty)
        XCTAssertEqual(DetailTableData(block)?.rows, [["2"]])
        XCTAssertNil(DetailTableData(.object(["columns": block["columns"], "rows": .array([.array([.integer(2)])])])))
    }

    func testMarkdownRetainsCodeAndLists() {
        let blocks = DetailMarkdownBlock.parse("# Result\n\n> Verified\n- first\n```swift\nlet n = 2\n```")
        XCTAssertEqual(blocks, [.title("Result"), .quote("Verified"), .list("• first"), .code("swift", "let n = 2")])
    }

    func testHistorySourceRetainsNumericalTokensAndNestedRevisions() throws {
        let first = #"{"schema_version":1,"blocks":[{"block_id":"a","type":"chart","fallback":"x = 1e-07","axis":1e-07}]}"#
        let nested = #"{"schema_version":1,"blocks":[{"block_id":"b","type":"markdown","fallback":"Escaped \" [ braces ]"}]}"#
        let packet = #"{"data":{"messages":[{"id":"n","content":"# + first +
            #","note_revisions":[{"id":"rev","content":"# + nested + #"}]}]}}"#
        let sources = DetailNoteSources(Data(packet.utf8))
        XCTAssertEqual(sources["n"], first)
        XCTAssertEqual(sources["rev"], nested)
        XCTAssertNil(sources["absent"])
        let value = try JSONDecoder().decode(WatchValue.self, from: Data(first.utf8))
        let digest = Data(("{\"content\":" + first + ",\"text\":\"x = 1e-07\"}").utf8).ownerDigest
        XCTAssertTrue(DetailRichContent(value, text: "x = 1e-07", digest: digest, raw: sources["n"]).verified)
    }

    @MainActor func testEqualOpenHistoriesPublishExactSourceInBothWindows() async throws {
        let held = Record<LoopbackHTTPS.Reply>()
        let fixture = try WatchFixture { request, response, _ in
            Self.historyReply(request, response: response, held: held)
        }
        defer { fixture.server.close() }
        let primary = WatchModel()
        let secondary = WatchModel(windowID: UUID())
        let peers = WatchWorkspacePeers(primary: primary)
        let stream = try await fixture.start(primary)
        defer { stream.cancel() }
        peers.register(secondary)
        try await waitForWatch { secondary.tickets.value != nil }

        let ticket = WatchDestination.ticket(.init("p", "t"))
        primary.open(ticket)
        primary.setPanel(.history)
        try await waitForWatch { held.values.count == 1 }
        secondary.open(ticket)
        secondary.setPanel(.history)
        try await waitForWatch { held.values.count == 2 }
        let original = #"{"schema_version":1,"blocks":[],"value":1e-07}"#
        let body = Data((#"{"data":{"messages":[{"id":"note","content":"# + original + #"}]}}"#).utf8)
        for response in held.values { response.send(200, bytes: body, headers: ["Content-Type": "application/json"]) }
        try await waitForWatch { primary.detail.value?.rawHistory != nil && secondary.detail.value?.rawHistory != nil }
        for model in [primary, secondary] {
            XCTAssertEqual(model.detail.value?.rawHistory, body)
            XCTAssertEqual(DetailNoteSources(model.detail.value?.rawHistory)["note"], original)
        }
        XCTAssertTrue(primary.client === secondary.client)
    }

    private static func historyReply(_ request: LoopbackHTTPS.Request, response: LoopbackHTTPS.Reply,
                                     held: Record<LoopbackHTTPS.Reply>) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects"): WatchFixture.projects(response)
        case ("GET", "/v1/tickets"): response.json(WatchFixture.page(tasks: []))
        case ("GET", "/v1/projects/p/tickets/t"):
            response.json(["data": ["task": WatchFixture.record("t", "p", "active")]])
        case ("GET", "/v1/projects/p/history"):
            guard WatchFixture.args(request) == ["task_id": "t", "limit": "40"] else { response.send(404); return true }
            held.add(response)
        default: return false
        }
        return true
    }

    @MainActor func testDetailLinksOnlyAllowCleanHTTPS() throws {
        XCTAssertTrue(DetailInline.allowed(try XCTUnwrap(URL(string: "https://example.invalid/check"))))
        XCTAssertFalse(DetailInline.allowed(try XCTUnwrap(URL(string: "file:///private/report"))))
        XCTAssertFalse(DetailInline.allowed(try XCTUnwrap(URL(string: "https://someone@example.invalid/check"))))
        let inert = #"<img src="https://example.invalid/image"> ![external](https://example.invalid/image)"#
        XCTAssertEqual(String(DetailInline.rendered(inert).characters), inert)
    }

    func testHTMLProducesNativeRunsAndFallsBackForActiveOrUnsupportedMarkup() throws {
        let document = try XCTUnwrap(DetailHTMLDocument(
            markup: #"<h3>A &amp; B</h3><p class="verified"><strong>Good</strong><br>More</p>"#,
            css: ".verified { color: #06c; font-style: italic }"
        ))
        XCTAssertEqual(document.blocks.first?.kind, .heading)
        let paragraph = try XCTUnwrap(document.blocks.last)
        XCTAssertTrue(paragraph.runs.contains { $0.text == "Good" && $0.style.bold && $0.style.italic })
        XCTAssertTrue(paragraph.runs.contains { $0.text == "\n" })
        XCTAssertNil(DetailHTMLDocument(markup: "<script>state()</script>", css: ""))
        XCTAssertNil(DetailHTMLDocument(markup: "<!DOCTYPE p SYSTEM 'file:///private/file'><p>Test</p>", css: ""))
        XCTAssertNil(DetailHTMLDocument(markup: "<p>Test</p>", css: "p { background-image: url(file:///private/file) }"))
        let matching = try XCTUnwrap(DetailHTMLDocument(
            markup: #"<ol class="list"><li>A</li><li>B</li></ol>"#,
            css: ".list li { font-weight: 700; color: #102030ff; padding: 1rem }"
        ))
        let markers = matching.blocks.compactMap { $0.runs.first?.text }
        XCTAssertEqual(markers, ["1. ", "2. "])
        XCTAssertTrue(matching.blocks[1].runs.allSatisfy { $0.style.bold })
    }

    func testScopedHistoryKeepsOnlyExactTicketAndTriageNotes() throws {
        let ticket = WatchID("p", "task")
        let triage = WatchID("p", "triage")
        let note: WatchValue = .object([
            "id": .string("n"), "project_id": .string("p"), "task_id": .string("task"),
            "triage_id": .string("triage"), "origin": .string("human_ui"),
            "author_session_id": .string("human"), "kind": .string("note"),
        ])
        XCTAssertTrue(try XCTUnwrap(DetailHistoryRecord(note, within: .ticket(ticket))).canRequestCorrection)
        XCTAssertEqual(DetailHistoryRecord(note, within: .triage(triage))?.target, .ticket(ticket))
        XCTAssertNil(DetailHistoryRecord(note, within: .ticket(.init("other", "task"))))
        XCTAssertEqual(DetailHistoryRecord.scoped([note, note], to: .ticket(ticket)).count, 1)
        let retracted: WatchValue = .object(note.fields.merging(["note_revision_state": .string("retracted")]) { _, new in new })
        XCTAssertFalse(try XCTUnwrap(DetailHistoryRecord(retracted, within: .ticket(ticket))).canRequestCorrection)
    }

    @MainActor func testHistoryPlacesAnAssociatedNoteOnlyOnce() {
        let event: WatchValue = .object(["data": .object(["message_id": .string("note")])])
        XCTAssertEqual(DetailHistory.notePlacements([.null, event, event]), ["note".opaqueID: 1])
    }

    @MainActor func testReceiptsRequireExactSubjectAndExplicitAcknowledgment() throws {
        let subject = NoteSubject.triage(.init("p", "triage"))
        let pickup: WatchValue = .object([
            "message_id": .string("n"), "triage_id": .string("triage"),
            "deliveries": .array([]), "delivery_status": .string("saved_for_pickup"),
        ])
        XCTAssertTrue(try DetailDeliverySnapshot(pickup, subject: subject, message: "n".opaqueID).savedForPickup)
        XCTAssertThrowsError(try DetailDeliverySnapshot(pickup, subject: .ticket(.init("p", "triage")), message: "n".opaqueID))
        XCTAssertThrowsError(try DetailDeliverySnapshot(pickup, subject: subject, message: "other".opaqueID))
        XCTAssertEqual(DetailDeliveryView.deliveryState(.object([
            "state": .string("queued"), "push_state": .string("provider_accepted"),
        ])), "Queued")
        XCTAssertEqual(DetailDeliveryView.deliveryState(.object(["state": .string("acknowledged")])), "Acknowledged")
    }

    @MainActor func testLinkedDeliveryRequiresExactProjectIDAndGeneration() {
        let selected = DetailDeliveryView.Exact(id: "delivery".opaqueID, generation: "7".opaqueID)
        let receipt = WatchValue.object(["project_id": .string("p"), "id": .string("delivery"),
                                         "recipient_authorization_generation": .string("7")])
        XCTAssertTrue(selected.matches(receipt, project: "p".opaqueID))
        XCTAssertFalse(selected.matches(receipt, project: "q".opaqueID))
        for changed in [["id": "other"], ["recipient_authorization_generation": "8"]] {
            let fields = receipt.fields.merging(changed.mapValues(WatchValue.string)) { _, value in value }
            XCTAssertFalse(selected.matches(.object(fields), project: "p".opaqueID))
        }
    }

    func testAttachmentLinkActionsStayWithExactTicketAndLinkState() throws {
        let ticket = WatchID("project", "ticket")
        let link: WatchValue = .object([
            "project_id": .string("project"), "task_id": .string("ticket"), "id": .string("file"),
            "revision": .integer(3), "mode": .string("managed"), "unlinked": .boolean(true),
            "keep_original": .boolean(true),
        ])
        XCTAssertEqual(DetailAttachmentLink(link, ticket: ticket)?.actions, [.describe, .restoreLink, .releaseOwnHold])
        XCTAssertNil(DetailAttachmentLink(link, ticket: .init("project", "other")))
        XCTAssertNil(DetailAttachmentLink(link, ticket: .init("other", "ticket")))
        XCTAssertEqual(try DetailAttachmentLink.exact(link, id: "file".opaqueID, ticket: ticket).revision, 3)
        XCTAssertThrowsError(try DetailAttachmentLink.exact(link, id: "another".opaqueID, ticket: ticket))
    }

    func testExactSourceAndRequestRejectOtherTickets() throws {
        let ticket = WatchID("p", "task")
        let row: WatchValue = .object([
            "id": .string("record"), "project_id": .string("p"), "task_id": .string("task"),
        ])
        XCTAssertEqual(try DetailSourceExecution(ticket: ticket, execution: "record").scoped(row), row)
        XCTAssertThrowsError(try DetailSourceExecution(ticket: .init("p", "other"), execution: "record").scoped(row))
        let task: WatchValue = .object([
            "id": .string("task"), "project_id": .string("p"),
            "active_verification_request_id": .string("record"),
        ])
        let request = try XCTUnwrap(DetailRequestReference(activeOn: task, ticket: ticket))
        XCTAssertEqual(try request.scoped(.object(["request": row])), row)
        XCTAssertThrowsError(try request.scoped(.object(["id": .string("record"), "project_id": .string("p")])))
    }

    @MainActor func testSignedRetractionRecoversCommittedReceiptWithoutSecondWrite() async throws {
        let command = UUID().uuidString.lowercased()
        let fixture = try WatchFixture { request, response, service in
            Self.correctionReply(request, response: response, service: service, command: command)
        }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }

        let target = NoteSubject.ticket(.init("p", "t"))
        let note = "original".opaqueID
        let source = DetailNoteCorrection(kind: .retraction, body: "The original instruction is superseded.",
                                          destination: "destination-v1")
        let client = fixture.client
        let scope = try await client.currentScope()
        let journal = DetailNoteCorrection.journal(target, message: note)
        let action = try source.ownerAction(on: target, message: note, using: client)
        fixture.device.permit()
        let pending = try await action.send(using: client, scope: scope,
                                            feature: .init(scope: journal, content: JSONEncoder().encode(source)))
        XCTAssertEqual(pending, .pending(command))
        let recovered = try await OwnerResult.recoverFeature(command, target: journal, using: client)
        guard case .committed(let id, let value) = recovered else { return XCTFail("Expected a committed retraction") }
        XCTAssertEqual(id.opaqueID, command.opaqueID)
        XCTAssertEqual(value["correction_of"].string.opaqueID, note)
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/commands/message_send" }.count, 1)
        try await client.retireFeature(journal, commandID: command)
        await client.close()
    }

    private static func correctionReply(_ request: LoopbackHTTPS.Request, response: LoopbackHTTPS.Reply,
                                        service: ScriptedService, command: String) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects"): WatchFixture.projects(response)
        case ("GET", "/v1/tickets"): response.json(WatchFixture.page(tasks: []))
        case ("GET", "/v1/projects/p/tickets/t/context"):
            let destination: [String: Any] = ["project_id": "p", "task_id": "t", "writable": true,
                                              "token": "destination-v1", "recipients": [["display": "Reviewer"]]]
            response.json(["data": ["owner_note_destination": destination]])
        case ("GET", "/v1/projects/p/messages/original/deliveries"):
            guard WatchFixture.args(request) == ["task_id": "t"] else { response.send(404); return true }
            response.json(["data": ["message_id": "original", "task_id": "t", "deliveries": [],
                                    "delivery_status": "saved_for_pickup"]])
        case ("POST", "/v1/command-admissions"):
            response.json(["command_id": command, "command_admission": ScriptedService.randomSecret()],
                          headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/commands/message_send"):
            guard service.verifiesCommand(request, projectIDInBody: true),
                  request.fields["kind"] as? String == "retraction",
                  request.fields["correction_of"] as? String == "original",
                  request.fields["expected_destination"] as? String == "destination-v1",
                  request.fields["recipient"] == nil else { response.send(403); return true }
            response.send(503)
        case ("GET", "/v1/commands/" + command):
            response.json(["command_id": command, "command_outcome": "committed",
                           "data": ["id": "revision", "project_id": "p", "task_id": "t", "correction_of": "original"]])
        default: return false
        }
        return true
    }
}
