import ChecklistTestFixtures
import ChecklistOwner
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistNeedsYou
@testable import ChecklistOverview
@testable import ChecklistPreferences
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistWatchCore
@testable import ChecklistWorkReview
@testable import ChecklistWorkspaceWindow
@testable import ChecklistDetailFeatures

final class P1DetailFeatureTests: XCTestCase {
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

    func testExactSourceRejectsOtherTickets() throws {
        let ticket = WatchID("p", "task")
        let row: WatchValue = .object([
            "id": .string("record"), "project_id": .string("p"), "task_id": .string("task"),
        ])
        XCTAssertEqual(try DetailSourceExecution(ticket: ticket, execution: "record").scoped(row), row)
        XCTAssertThrowsError(try DetailSourceExecution(ticket: .init("p", "other"), execution: "record").scoped(row))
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
