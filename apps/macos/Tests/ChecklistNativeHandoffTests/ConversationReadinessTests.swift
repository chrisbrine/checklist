@testable import ChecklistOwner
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistNativeHandoff

final class ConversationReadinessTests: XCTestCase, @unchecked Sendable {
    private let ticket = WatchID("project-a", "ticket-a")

    func testSessionReadRejectsForeignMalformedAndDuplicateRows() throws {
        let row = session()
        let valid = try TicketConversation.decode(ticket, response: .object(["sessions": .array([row])]))
        XCTAssertEqual(valid.map(\.id), ["session-a".opaqueID])
        XCTAssertEqual(valid[0].proofLabel, "Verified app-level proof")
        XCTAssertNil(valid[0].access)

        let foreign = session(["project_id": .string("project-b")])
        let malformed = session(["authorization_generation": .null])
        for rows in [[row, foreign], [malformed], [row, row]] {
            XCTAssertThrowsError(try TicketConversation.decode(ticket, response: .object(["sessions": .array(rows)])))
        }
        XCTAssertThrowsError(try TicketConversation.decode(ticket, response: .object(["sessions": .string("unknown")])))
    }

    func testCurrentHandlerRequiresExactTicketSessionAndGeneration() throws {
        let row = try TicketConversation(ticket: ticket, record: session())
        XCTAssertTrue(row.isCurrentHandler(for: ticket, record: ticketRow()))
        XCTAssertFalse(row.isCurrentHandler(for: ticket, record: ticketRow(generation: "4")))
        XCTAssertFalse(row.isCurrentHandler(for: ticket, record: ticketRow(handler: "other-session")))
        XCTAssertFalse(row.isCurrentHandler(for: ticket, record: ticketRow(routeTicket: "other-ticket")))
        XCTAssertFalse(row.isCurrentHandler(for: ticket, record: ticketRow(role: "orchestrator")))
    }

    func testSettingsReadinessRequiresOneQualifiedCurrentHandler() throws {
        let row = session(["installation": .string("install-a"), "role": .string("worker")])
        let active = try TicketConversation(ticket: ticket, record: row)
        XCTAssertEqual(TicketConversation.readinessHandler([active], for: ticket, record: ticketRow())?.id, active.id)
        XCTAssertNil(TicketConversation.readinessHandler([active, active], for: ticket, record: ticketRow()))
        XCTAssertNil(TicketConversation.readinessHandler([active], for: ticket, record: ticketRow(generation: "4")))
        let unqualified = try TicketConversation(ticket: ticket, record: session())
        XCTAssertNil(TicketConversation.readinessHandler([unqualified], for: ticket, record: ticketRow()))
    }

    func testConnectionAccessRequiresExactInstallationWorkerAndProvider() throws {
        let active = session(["installation": .string("install-a"), "role": .string("worker")])
        let access = try XCTUnwrap(ConversationAccess(ticket: ticket, record: active))
        XCTAssertEqual(access.operation, .disconnect)
        for variation in unavailableCases() { XCTAssertNil(ConversationAccess(ticket: ticket, record: variation)) }

        let revoked = session([
            "installation": .string("install-a"), "role": .string("worker"),
            "state": .string("revoked"), "owner_revoked": .boolean(true),
        ])
        let allow = try XCTUnwrap(ConversationAccess(ticket: ticket, record: revoked))
        XCTAssertEqual(allow.operation, .allow)
        XCTAssertNotEqual(access, allow)
        XCTAssertEqual(access.feature, allow.feature)
        XCTAssertNotEqual(access.commandFeature.content, allow.commandFeature.content)
        let rotated = session([
            "installation": .string("install-a"), "role": .string("worker"), "authorization_generation": .string("4"),
        ])
        let reconnected = try XCTUnwrap(ConversationAccess(ticket: ticket, record: rotated))
        XCTAssertEqual(reconnected.feature, access.feature)
        XCTAssertNotEqual(reconnected.commandFeature.content, access.commandFeature.content)
    }

    func testConnectionWritePinsScopeAndDoesNotSignAfterDeselection() async throws {
        let row = session(["installation": .string("install-a"), "role": .string("worker")])
        let access = try XCTUnwrap(ConversationAccess(ticket: ticket, record: row))
        let client = ChecklistClient(origin: try ServerOrigin("https://checklist.example"))
        let action = try access.action(using: client, selected: { false })
        XCTAssertEqual(action.intent.method, "connection_revoke")
        XCTAssertNil(action.intent.route)
        let actual = try JSONDecoder().decode(WatchValue.self, from: action.intent.arguments)
        XCTAssertEqual(actual, .object([
            "project_id": .string("project-a"), "task_id": .string("ticket-a"), "session_id": .string("session-a"),
            "installation": .string("install-a"), "expected_revision": .integer(7),
            "authorization_generation": .string("3"),
        ]))
        do {
            try await action.verify()
            XCTFail("Deselection must stop authorization before the session request")
        } catch WatchIssue.changed {}
        await client.close()
    }

    func testConnectionReceiptRetainsPendingRecoveryAndRejectsWrongSession() throws {
        let row = session(["installation": .string("install-a"), "role": .string("worker")])
        let access = try XCTUnwrap(ConversationAccess(ticket: ticket, record: row))
        XCTAssertThrowsError(try access.receipt(.object(["session_id": .string("other"), "disconnected": .boolean(true)])))
        XCTAssertThrowsError(try access.receipt(.object(["session_id": .string("session-a"), "disconnected": .boolean(true)])))
        let received = try access.receipt(.object([
            "project_id": .string("project-a"), "session_id": .string("session-a"), "disconnected": .boolean(true),
            "authorization_generation": .string("4"), "revision": .integer(8), "state": .string("revoked"),
            "released_attempt_ids": .array([]),
            "pending_attempt_ids": .array([.string("attempt-a")]),
        ]))
        XCTAssertEqual(received, "Conversation disconnected. Retained claims need recovery.")
    }

    private func unavailableCases() -> [WatchValue] {
        [
            session(["role": .string("worker")]),
            session(["installation": .string("install-a"), "role": .string("assistant")]),
            session(["installation": .string("install-a"), "role": .string("worker"), "provider": .string("imported")]),
            session(["installation": .string("install-a"), "role": .string("worker"), "state": .string("ended")]),
            session(["installation": .string("install-a"), "role": .string("worker"), "authorization_generation": .integer(3)]),
            session(["installation": .string("install-a"), "role": .string("worker"), "authorization_generation": .string("03")]),
        ]
    }

    private func session(_ extra: [String: WatchValue] = [:]) -> WatchValue {
        let base: [String: WatchValue] = [
            "id": .string("session-a"), "project_id": .string("project-a"), "revision": .integer(7),
            "provider": .string("claude"), "state": .string("active"), "label": .string("Fixture"),
            "authorization_generation": .string("3"), "proof_level": .string("app_level"),
        ]
        return .object(base.merging(extra) { _, value in value })
    }

    private func ticketRow(handler: String = "session-a", generation: String = "3",
                           routeTicket: String = "ticket-a", role: String = "handler") -> WatchValue {
        let recipient: WatchValue = .object([
            "session_id": .string(handler), "authorization_generation": .string(generation), "role": .string(role),
        ])
        return .object([
            "project_id": .string("project-a"), "id": .string("ticket-a"),
            "owner_note_destination": .object([
                "project_id": .string("project-a"), "task_id": .string(routeTicket), "recipients": .array([recipient]),
            ]),
        ])
    }
}
