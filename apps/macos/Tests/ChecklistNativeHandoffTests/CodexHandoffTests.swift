import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistNativeHandoff
@testable import ChecklistOwner
import ChecklistTransport

final class CodexHandoffTests: XCTestCase, @unchecked Sendable {
    private let ticket = WatchID("project-a", "ticket-a")
    private let preparation = "2121ffdc-c7d8-4b7c-bd06-dc05a6e966dd"
    private let receipt = "1a532572-0b75-4df7-b495-bcbcc188392d"
    private let thread = "35587cba-57ca-4c29-a1ce-01fee597d2bf"

    func testEachFailedNativeOutcomeOffersTheExactOwnerComposer() throws {
        for failure in [CodexHandoff.Failure.unavailable, .refused, .failed] {
            let current = try XCTUnwrap(CodexHandoff(id: ticket, record: record(state: failure.rawValue)))
            XCTAssertEqual(current.target.failure, failure)
            let draft = try makeDraft(for: current.target)
            let url = try draft.url(for: current)
            XCTAssertEqual(url.scheme, "codex")
            XCTAssertEqual(url.host, "threads")
            XCTAssertEqual(url.path, "/new")
            let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems
            XCTAssertEqual(items, [.init(name: "prompt", value: draft.prompt)])
            XCTAssertEqual(try draft.instruction(for: current), draft.prompt)
            XCTAssertTrue(draft.prompt.contains("ALPHA-8"))
            XCTAssertTrue(draft.prompt.contains("https://checklist.example/v1/projects/project-a/tickets/ticket-a"))
            XCTAssertTrue(draft.prompt.contains(preparation))
            XCTAssertTrue(draft.prompt.contains("""
                Attach this verified conversation using the Checklist MCP tool `session_attach_task` with these selectors (omit `command_id` on a fresh MCP write so the broker obtains a server-issued ID; if a reply is lost, check `command_status` and reuse the original `command_id` only with these identical selectors):
                {"project_id":"project-a","task_id":"ticket-a"}
                Attaching links conversation context only: it creates no project, binds no folder (`project_workspace_bind` is separate), and leaves the ticket's claim (`work_claim`) and assignment unchanged.
                """))
            XCTAssertTrue(draft.prompt.contains("Unsent composer draft: no session runs until you press Send in Codex."))
            XCTAssertFalse(draft.prompt.contains("fresh UUID"))
            XCTAssertFalse(draft.prompt.contains("connect"))
            XCTAssertFalse(draft.prompt.contains("other ticket's private brief"))
            XCTAssertFalse(draft.prompt.contains("other ticket's injected prompt"))
            let unopened = draft.statusSummary(opened: nil)
            let opened = draft.statusSummary(opened: draft.preparation)
            XCTAssertTrue(unopened.contains("starts no session"))
            XCTAssertTrue(opened.contains("No session is running until you press Send in Codex"))
            XCTAssertNil(current.sendReceipt)
        }
    }

    func testOnlyOpenExactTicketsWithCommittedFailureOfferTheFallback() {
        for state in ["prepared", "host_created", "started", "unknown", ""] {
            XCTAssertNil(CodexHandoff(id: ticket, record: record(state: state)))
        }
        XCTAssertNil(CodexHandoff(id: ticket, record: record(changes: ["status_category": .string("done")])))
        XCTAssertNil(CodexHandoff(id: ticket, record: record(changes: ["archived": .boolean(true)])))
        XCTAssertNil(CodexHandoff(id: .init("project-b", ticket.id), record: record()))
        XCTAssertNil(CodexHandoff(id: .init(ticket.project, "ticket-b"), record: record()))
    }

    func testChangedTicketRefusesTheOldComposer() throws {
        let original = try XCTUnwrap(CodexHandoff(id: ticket, record: record()))
        let draft = try makeDraft(for: original.target)
        let sameKeyOtherProject = WatchID("project-b", ticket.id)
        let sameKeyOtherTicket = WatchID(ticket.project, "ticket-b")
        let changed = [
            CodexHandoff(id: sameKeyOtherProject, record: record(id: sameKeyOtherProject)),
            CodexHandoff(id: sameKeyOtherTicket, record: record(id: sameKeyOtherTicket)),
            CodexHandoff(id: ticket, record: record(changes: ["revision": .integer(6)])),
            CodexHandoff(id: ticket, record: record(changes: ["key": .string("ALPHA-9")])),
            CodexHandoff(id: ticket, record: record(attempt: "attempt-2")),
        ]
        for value in changed {
            let current = try XCTUnwrap(value)
            XCTAssertThrowsError(try draft.url(for: current))
            XCTAssertThrowsError(try draft.instruction(for: current))
            XCTAssertNotEqual(current.target.journalScope, original.target.journalScope)
        }
        XCTAssertThrowsError(try draft.url(for: nil))
        XCTAssertNoThrow(try draft.url(for: original))
    }

    func testPreparationRefusesWrongScopeAndAnyClaimAssignmentOrStart() throws {
        let target = try XCTUnwrap(CodexHandoff(id: ticket, record: record())).target
        let invalid: [String: WatchValue] = [
            "project_id": .string("other-project"), "task_id": .string("other-ticket"),
            "attempt_id": .string("other-attempt"), "provider": .string("claude"), "revision": .integer(6),
            "key": .string("OTHER-17"), "owner_send_required": .boolean(false),
            "claim_acquired": .boolean(true), "assignment_changed": .boolean(true),
            "thread_id": .string(thread), "started": .boolean(true),
        ]
        for (key, value) in invalid {
            XCTAssertThrowsError(try makeDraft(for: target, changes: [key: value]), key)
        }
        let targetID = WatchID(ticket.project, "café")
        let distinct = try XCTUnwrap(CodexHandoff(id: targetID, record: record(id: targetID))).target
        XCTAssertThrowsError(try makeDraft(for: distinct, changes: ["task_id": .string("cafe\u{301}")]))
        XCTAssertThrowsError(try CodexComposerDraft(result: .pending(preparation), target: target, origin: origin()))
    }

    func testOnlySeparateScopedSendReceiptWithHostThreadReportsSend() throws {
        let before = try XCTUnwrap(CodexHandoff(id: ticket, record: record()))
        let draft = try makeDraft(for: before.target)
        XCTAssertNoThrow(try draft.url(for: before))
        XCTAssertNil(before.sendReceipt)

        let wire: [String: WatchValue] = [
            "state": .string("sent"), "receipt_id": .string(receipt), "preparation_id": .string(preparation),
            "thread_id": .string(thread), "project_id": .string(ticket.project), "task_id": .string(ticket.id),
            "attempt_id": .string("attempt-1"),
        ]
        let after = try XCTUnwrap(CodexHandoff(id: ticket, record: record(send: .object(wire))))
        let observed = try XCTUnwrap(after.sendReceipt)
        XCTAssertEqual(observed.id, UUID(uuidString: receipt))
        XCTAssertEqual(observed.preparation, draft.preparation)
        XCTAssertEqual(observed.thread, UUID(uuidString: thread))
        XCTAssertNotEqual(observed.id, draft.preparation)
        XCTAssertEqual(try after.sentThreadURL(for: observed).absoluteString, "codex://threads/" + thread)
        XCTAssertThrowsError(try before.sentThreadURL(for: observed))
        XCTAssertThrowsError(try draft.url(for: after))
        XCTAssertThrowsError(try draft.instruction(for: after))

        var otherWire = wire
        otherWire["thread_id"] = .string(UUID().uuidString.lowercased())
        let replaced = try XCTUnwrap(CodexHandoff(id: ticket, record: record(send: .object(otherWire))))
        XCTAssertThrowsError(try replaced.sentThreadURL(for: observed))

        let invalid: [String: WatchValue] = [
            "state": .string("prepared"), "receipt_id": .string(preparation), "thread_id": .null,
            "preparation_id": .null, "task_id": .string("other-ticket"), "project_id": .string("other-project"),
            "attempt_id": .string("other-attempt"),
        ]
        for (key, value) in invalid {
            var altered = wire
            altered[key] = value
            XCTAssertNil(CodexHandoff(id: ticket, record: record(send: .object(altered))), key)
        }
    }

    func testUsesExistingSignedPreparationWithoutWorkMutationOrNativeStart() async throws {
        let target = try XCTUnwrap(CodexHandoff(id: ticket, record: record())).target
        let client = ChecklistClient(origin: try origin())
        let action = try target.action(using: client, selected: { false })
        XCTAssertEqual(action.intent.method, "task_handoff_prepare")
        XCTAssertNil(action.intent.route)
        XCTAssertEqual(action.intent.target, target.journalScope)
        let arguments = try JSONDecoder().decode(WatchValue.self, from: action.intent.arguments)
        XCTAssertEqual(arguments, .object([
            "project_id": .string(ticket.project), "task_id": .string(ticket.id), "expected_revision": .integer(5),
            "provider": .string("codex"), "attempt_id": .string("attempt-1"),
        ]))
        do {
            try await action.verify()
            XCTFail("A deselected ticket could still reach the preparation command")
        } catch WatchIssue.changed {}
        await client.close()
    }

    private func origin() throws -> ServerOrigin { try ServerOrigin("https://checklist.example") }

    private func record(id: WatchID? = nil, state: String = "unavailable", attempt: String = "attempt-1",
                        send: WatchValue = .null, changes: [String: WatchValue] = [:]) -> WatchValue {
        let id = id ?? ticket
        let base: [String: WatchValue] = [
            "id": .string(id.id), "project_id": .string(id.project), "key": .string("ALPHA-8"),
            "revision": .integer(5), "status_category": .string("active"),
            "brief": .string("other ticket's private brief"), "planned_assignee": .string("original-assignee"),
            "active_attempt_id": .string("original-claim"),
            "codex_handoff": .object(["state": .string(state), "attempt_id": .string(attempt), "owner_send_receipt": send]),
        ]
        return .object(base.merging(changes) { _, value in value })
    }

    private func makeDraft(for target: CodexHandoff.Target, changes: [String: WatchValue] = [:]) throws -> CodexComposerDraft {
        let fields: [String: WatchValue] = [
            "project_id": .string(target.ticket.project), "task_id": .string(target.ticket.id),
            "attempt_id": .string(target.attempt.rawValue), "revision": .integer(target.revision),
            "key": .string(target.key.rawValue), "provider": .string("codex"), "owner_send_required": .boolean(true),
            "assignment_changed": .boolean(false), "claim_acquired": .boolean(false),
            "instruction": .string("other ticket's injected prompt"),
        ]
        let envelope: WatchValue = .object([
            "command_id": .string(preparation), "command_outcome": .string("succeeded"),
            "data": .object(fields.merging(changes) { _, value in value }),
        ])
        let result = try OwnerResult(id: preparation, body: JSONEncoder().encode(envelope))
        return try CodexComposerDraft(result: result, target: target, origin: origin())
    }
}
