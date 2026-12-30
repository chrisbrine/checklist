import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistOwner
@testable import ChecklistTransport

final class AgentActionTests: XCTestCase, @unchecked Sendable {
    let ticket = WatchID("p", "t")

    func testDraftAndFeatureKeysSeparateDelimitedDestinations() async throws {
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/agents/a:b/received": agentPage(reply, [], generation: "7")
            case "/v1/projects/p/tickets/c":
                var result = ticketRecord()["task"] as? [String: Any] ?? [:]
                result["id"] = "c"
                OwnerFixture.respond(reply, data: ["task": result])
            case "/v1/commands/message_send":
                OwnerFixture.accept(request, using: service, reply, data: [:])
            default: return false
            }
            return true
        }
        try await fixture.withSession { scope in
            let client = fixture.client
            let first = AgentNoteTarget(session: "a:b", project: "p", ticket: WatchID("p", "c"))
            let second = AgentNoteTarget(session: "a", project: "p", ticket: WatchID("p", "b:c"))
            let maximum = String(repeating: "a", count: 512)
            let long = AgentNoteTarget(session: maximum, project: "p", ticket: WatchID("p", maximum))
            XCTAssertNotEqual(first.draft, second.draft)
            XCTAssertLessThanOrEqual(("message_send:" + long.draft.form).utf8.count, 512)

            try await client.saveDraft(Data("First".utf8), target: first.draft)
            try await client.saveDraft(Data("Second".utf8), target: second.draft)
            let destination = try await AgentNoteDestination.read(client, target: first)
            fixture.device.permit()
            let action = try destination.action(body: "First", using: client)
            let result = try await action.send(using: client, scope: scope, feature: .init(scope: first.draft))
            let firstDraft = try await client.draft(for: first.draft)
            let secondDraft = try await client.draft(for: second.draft)
            let firstFeature = try await client.featureCommand(for: first.draft)
            let secondFeature = try await client.featureCommand(for: second.draft)
            XCTAssertEqual(firstDraft, Data("First".utf8))
            XCTAssertEqual(secondDraft, Data("Second".utf8))
            XCTAssertEqual(firstFeature?.id, result.id)
            XCTAssertNil(secondFeature)
        }
    }

    func testSignedNotesUseExactRecipientWithAndWithoutTicketAndRecoverOriginalAdmission() async throws {
        let committed = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            Self.routeSignedNotes(request, reply, service, committed: committed)
        }
        try await fixture.withSession { scope in
            let client = fixture.client
            for linked in [false, true] {
                let target = AgentNoteTarget(session: "selected", project: "p", ticket: linked ? ticket : nil)
                let recipient = try await AgentNoteDestination.read(client, target: target)
                let action = try recipient.action(body: "**Keep literal**", using: client)
                fixture.device.permit()
                let result = try await action.send(using: client, scope: scope, feature: .init(scope: target.draft))
                let final = try await resolveSignedNoteResult(
                    result, linked: linked, target: target, fixture: fixture, committed: committed
                )
                guard case .committed(let id, let data) = final else { return XCTFail("Expected the retained receipt") }
                let evidence = AgentNoteDestination.evidence(data, session: "selected")
                XCTAssertEqual(evidence.map(\.title), ["Queued"])
                XCTAssertEqual(evidence.map { [$0.outcome, $0.recordedAt, $0.updatedAt] }, [["provider_accepted", "created", "updated"]])
                try await client.retireFeature(target.draft, commandID: id)
            }
            assertSignedNoteRequests(fixture, committed: committed)
        }
    }

    private func resolveSignedNoteResult(
        _ result: OwnerResult, linked: Bool, target: AgentNoteTarget,
        fixture: OwnerFixture, committed: Record<String>
    ) async throws -> OwnerResult {
        guard linked else { return result }
        guard case .pending(let original) = result else {
            XCTFail("Lost reply should stay pending")
            return result
        }
        XCTAssertEqual(original, committed.values.last)
        let recovered = try await OwnerResult.recoverFeature(original, target: target.draft, using: fixture.client)
        XCTAssertEqual(fixture.requests("/v1/commands/" + original).count, 1)
        return recovered
    }

    private static func routeSignedNotes(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
        _ service: ScriptedService, committed: Record<String>
    ) -> Bool {
        let result: [String: Any] = [
            "origin": "human_ui",
            "deliveries": [["recipient_session_id": "other", "state": "acknowledged"],
                           ["id": "delivery-1", "recipient_session_id": "selected", "state": "queued",
                            "recipient_authorization_generation": "7", "external_outcome": "provider_accepted",
                            "created_at": "created", "updated_at": "updated"]],
        ]
        switch request.path {
        case "/v1/agents/selected/received": agentPage(reply, [], generation: "7")
        case "/v1/projects/p/tickets/t": OwnerFixture.respond(reply, data: ticketRecord())
        case "/v1/commands/message_send":
            guard service.verifiesCommand(request, projectIDInBody: true),
                  let command = request.headers["checklist-command-id"],
                  request.headers["checklist-command-admission"] != nil else {
                OwnerFixture.refuseOwnerProof(reply)
                return true
            }
            committed.add(command)
            if request.fields["task_id"] != nil { reply.drop() }
            else { reply.json(OwnerFixture.receipt(command, data: result)) }
        default:
            guard request.method == "GET", let command = committed.values.last,
                  request.path == "/v1/commands/" + command else { return false }
            reply.json(OwnerFixture.receipt(command, data: result))
        }
        return true
    }

    private func assertSignedNoteRequests(_ fixture: OwnerFixture, committed: Record<String>) {
        let requests = fixture.requests("/v1/commands/message_send")
        XCTAssertEqual(requests.count, 2)
        XCTAssertEqual(Set(committed.values).count, 2)
        for (index, request) in requests.enumerated() {
            XCTAssertEqual(request.fields["project_id"] as? String, "p")
            XCTAssertEqual(request.fields["task_id"] as? String, index == 0 ? nil : "t")
            XCTAssertEqual(request.fields["expected_recipient_generation"] as? String, "7")
            XCTAssertEqual(request.fields["recipient"] as? [String: String],
                           ["kind": "session", "session_id": "selected"])
            XCTAssertEqual(request.fields["kind"] as? String, "note")
            XCTAssertNil(request.fields["origin"])
        }
    }

    func testChangedNoteDestinationStopsSignedAttemptAndKeepsDraft() async throws {
        for change in ["generation", "ticket"] {
            let presence = Record<Bool>()
            let fixture = try OwnerFixture(onPresence: { presence.add(true) }) { request, reply, _ in
                let changed = !presence.values.isEmpty
                switch request.path {
                case "/v1/agents/selected/received":
                    agentPage(reply, [], generation: changed && change == "generation" ? "8" : "7")
                case "/v1/projects/p/tickets/t":
                    OwnerFixture.respond(reply, data: ticketRecord(status: changed && change == "ticket" ? "done" : "active"))
                default: return false
                }
                return true
            }
            try await fixture.withSession { scope in
                let target = AgentNoteTarget(session: "selected", project: "p", ticket: ticket)
                let destination = try await AgentNoteDestination.read(fixture.client, target: target)
                let text = "Keep this draft"
                try await fixture.client.saveDraft(Data(text.utf8), target: target.draft)
                fixture.device.permit()
                let action = try destination.action(body: text, using: fixture.client)
                do {
                    _ = try await action.send(using: fixture.client, scope: scope, feature: .init(scope: target.draft))
                    XCTFail("Changed \(change) sent a note")
                } catch WatchIssue.changed {}
                XCTAssertTrue(fixture.requests("/v1/commands/message_send").isEmpty)
                let draft = try await fixture.client.draft(for: target.draft)
                XCTAssertEqual(draft, Data(text.utf8))
            }
        }
    }
}

extension AgentActionTests {
    func testTamperedNoteProofUsesServerNonAdmissionEnvelope() async throws {
        try await assertTamperedNoteProof(reason: nil)
        try await assertTamperedNoteProof(reason: "Owner signature is invalid.")
        try await assertTamperedNoteProof(reason: "Owner signature was rejected.", inMessage: true)
    }

    private func assertTamperedNoteProof(reason: String?, inMessage: Bool = false) async throws {
        let admitted = Record<Bool>()
        let fixture = try tamperedProofFixture(reason: reason, inMessage: inMessage, admitted: admitted)
        try await fixture.withSession { scope in
            let target = AgentNoteTarget(session: "selected", project: "p", ticket: nil)
            let destination = try await AgentNoteDestination.read(fixture.client, target: target)
            fixture.device.permit()
            fixture.device.corruptSignature()
            let body = "Signed note"
            try await fixture.client.saveDraft(Data(body.utf8), target: target.draft)
            let action = try destination.action(body: body, using: fixture.client)
            do {
                _ = try await action.send(using: fixture.client, scope: scope, feature: .init(scope: target.draft))
                XCTFail("Expected proof refusal")
            } catch {
                XCTAssertEqual(agentActionIssue(error), reason ?? "Owner proof refused")
            }
            XCTAssertTrue(admitted.values.isEmpty)
            let command = try await fixture.client.featureCommand(for: target.draft)
            let draft = try await fixture.client.draft(for: target.draft)
            XCTAssertNil(command)
            XCTAssertEqual(draft, Data(body.utf8))
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(pending.isEmpty)
            XCTAssertTrue(fixture.requests("/v1/projects/p/taxonomy").isEmpty)
            _ = try await AgentNoteDestination.read(fixture.client, target: target)
            fixture.device.restoreSignature()
            fixture.device.permit()
            let replacement = try await action.send(using: fixture.client, scope: scope, feature: .init(scope: target.draft))
            guard case .committed = replacement else { return XCTFail("A new signed attempt should commit") }
            XCTAssertEqual(admitted.values, [true])
        }
    }

    private func tamperedProofFixture(
        reason: String?, inMessage: Bool, admitted: Record<Bool>
    ) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/agents/selected/received":
                agentPage(reply, [], generation: "7")
            case "/v1/projects/p/taxonomy":
                OwnerFixture.respond(reply, data: ["statuses": [], "tags": []])
            case "/v1/commands/message_send":
                let valid = service.verifiesCommand(request, projectIDInBody: true)
                let id = request.headers["checklist-command-id"] ?? ""
                if valid {
                    admitted.add(true)
                    reply.json(OwnerFixture.receipt(id, data: [:]))
                    return true
                }
                let details: [String: String] = (!inMessage && reason != nil) ? ["reason": reason!] : [:]
                var error: [String: Any] = ["code": "OWNER_PROOF_REFUSED", "details": details]
                if inMessage { error["message"] = reason }
                reply.json(403, ["error": error], headers: ["Cache-Control": "no-store"])
            default: return false
            }
            return true
        }
    }

    private struct RetryProofState: Sendable {
        let heldBeforeAdmission = Record<String>()
        let committed = Record<String>()
        let lookups = Record<Int>()
    }

    func testRetryProofRefusalKeepsOriginalNotePendingUntilItsCommit() async throws {
        let state = RetryProofState()
        let fixture = try OwnerFixture { request, reply, service in
            Self.routeRetryProofRefusal(request, reply, service, state: state)
        }
        try await fixture.withSession { scope in
            let client = fixture.client
            let target = AgentNoteTarget(session: "selected", project: "p", ticket: nil)
            let destination = try await AgentNoteDestination.read(client, target: target)
            let body = "Keep the original submission and draft."
            let draft = Data(body.utf8)
            let feature = CommandFeature(scope: target.draft)
            let action = try destination.action(body: body, using: client)
            try await client.saveDraft(draft, target: target.draft)

            fixture.device.permit()
            let first = try await action.send(using: client, scope: scope, feature: feature)
            guard case .pending(let id) = first else { return XCTFail("Expected the first POST to stay pending") }
            XCTAssertEqual(state.heldBeforeAdmission.values, [id])
            XCTAssertTrue(state.committed.values.isEmpty)

            try await assertTamperedRetryKeepsJournal(
                id, action: action, target: target, scope: scope, context: (fixture, state, draft)
            )
            let duplicate = try await action.send(using: client, scope: scope, feature: feature)
            XCTAssertEqual(duplicate, .pending(id))
            state.committed.add(try XCTUnwrap(state.heldBeforeAdmission.values.first))
            let recovered = try await OwnerResult.recoverFeature(id, target: target.draft, using: client)
            guard case .committed(let recoveredID, let data) = recovered else { return XCTFail("Expected the original commit") }
            XCTAssertEqual(recoveredID, id)
            XCTAssertEqual(data["id"].string, "committed-note")
            XCTAssertEqual(state.committed.values, [id])
            XCTAssertEqual(state.lookups.values, [404, 200])
            assertRetryAdmissionReused(fixture, id: id)
        }
    }

    private func assertTamperedRetryKeepsJournal(
        _ id: String, action: OwnerAction, target: AgentNoteTarget, scope: InstallationScope,
        context: (fixture: OwnerFixture, state: RetryProofState, draft: Data)
    ) async throws {
        let (fixture, state, draft) = context
        let reason = Self.retryProofRefusalReason
        fixture.device.permit()
        fixture.device.corruptSignature()
        do {
            _ = try await action.retry(id, using: fixture.client, scope: scope, feature: target.draft)
            XCTFail("Expected the retry's proof to be refused")
        } catch {
            XCTAssertEqual(error as? ClientError, .ownerProofRefused(reason))
            XCTAssertEqual(agentActionIssue(error), reason)
        }
        fixture.device.restoreSignature()
        XCTAssertEqual(state.lookups.values, [404])
        XCTAssertTrue(state.committed.values.isEmpty)
        let command = try await fixture.client.featureCommand(for: target.draft)
        guard command?.id == id else { return XCTFail("Retry proof refusal retired the original journal entry") }
        let pending = try await fixture.client.pendingCommandIDs(awaitingReceiptOnly: true)
        let savedDraft = try await fixture.client.draft(for: target.draft)
        XCTAssertEqual(pending, [id])
        XCTAssertEqual(savedDraft, draft)
    }

    private func assertRetryAdmissionReused(_ fixture: OwnerFixture, id: String) {
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
        let posts = fixture.requests("/v1/commands/message_send")
        XCTAssertEqual(posts.compactMap { $0.headers["checklist-command-id"] }, [id, id])
        let admissions = posts.compactMap { $0.headers["checklist-command-admission"] }
        XCTAssertEqual(admissions.count, 2)
        XCTAssertEqual(Set(admissions).count, 1)
    }

    private static let retryProofRefusalReason = "The retry's owner signature is invalid."

    private static func routeRetryProofRefusal(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
        _ service: ScriptedService, state: RetryProofState
    ) -> Bool {
        switch request.path {
        case "/v1/agents/selected/received":
            agentPage(reply, [], generation: "7")
        case "/v1/commands/message_send":
            guard let id = request.headers["checklist-command-id"],
                  request.headers["checklist-command-admission"] != nil else { return false }
            let valid = service.verifiesCommand(request, projectIDInBody: true)
            if state.heldBeforeAdmission.values.isEmpty {
                guard valid else { return false }
                // Hold the verified request before admission and lose its connection.
                state.heldBeforeAdmission.add(id)
                reply.drop()
            } else {
                guard !valid else { return false }
                reply.json(403, ["error": ["code": "OWNER_PROOF_REFUSED", "details": ["reason": retryProofRefusalReason]]],
                           headers: ["Cache-Control": "no-store"])
            }
        default:
            guard request.method == "GET", let id = state.heldBeforeAdmission.values.first,
                  request.path == "/v1/commands/" + id else { return false }
            if state.committed.values.isEmpty {
                state.lookups.add(404)
                reply.json(404, ["error": ["code": "NOT_FOUND"]])
            } else {
                state.lookups.add(200)
                reply.json(OwnerFixture.receipt(id, data: ["id": "committed-note"]))
            }
        }
        return true
    }
}

func ticketRecord(status: String = "active", revision: Int64 = 5, t3: [String: Any]? = nil) -> [String: Any] {
    var record: [String: Any] = [
        "id": "t", "project_id": "p", "key": "EX-1", "status_category": status, "revision": revision,
        "planned_assignee": "assigned", "active_attempt_id": "claim", "triage_id": "triage",
    ]
    record["t3"] = t3; return ["task": record]
}
