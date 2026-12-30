import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistOwner
@testable import ChecklistTransport

private struct RefusedReceiptState: Sendable {
    let code: String
    let committed = Record<String>()
    let lookups = Record<Int>()
}

extension AgentActionTests {
    func testCommittedNoteWithRefusedReceiptRecoversWithoutSendingAgain() async throws {
        for code in ["FORBIDDEN", "RECEIPT_UNAVAILABLE"] {
            try await assertCommittedNoteWithRefusedReceipt(code: code)
        }
    }

    private func assertCommittedNoteWithRefusedReceipt(code: String) async throws {
        let state = RefusedReceiptState(code: code)
        let fixture = try OwnerFixture { request, reply, service in
            Self.routeCommittedNoteWithRefusedReceipt(request, reply, service, state: state)
        }
        try await fixture.withSession { scope in
            let client = fixture.client
            let target = AgentNoteTarget(session: "selected", project: "p", ticket: nil)
            let body = "Keep this until the receipt is recovered."
            let draft = Data(body.utf8)
            let destination = try await AgentNoteDestination.read(client, target: target)
            let action = try destination.action(body: body, using: client)
            let feature = CommandFeature(scope: target.draft)
            try await client.saveDraft(draft, target: target.draft)
            fixture.device.permit()
            let result: OwnerResult
            do { result = try await action.send(using: client, scope: scope, feature: feature) }
            catch { return XCTFail("\(code) lost the outcome of a committed note: \(error)") }
            guard case .pending(let id) = result else { return XCTFail("Expected the original command to stay pending") }
            XCTAssertEqual(state.committed.values, [id])
            let pending = try await client.pendingCommandIDs()
            XCTAssertEqual(pending, [id])
            XCTAssertTrue(fixture.requests("/v1/projects/p/taxonomy").isEmpty)
            do {
                _ = try await client.featureCommand(for: target.draft)
                XCTFail("A receiptless 403 should fence this project")
            } catch ClientError.revoked {}
            try await assertReopenedNoteRecovery(
                id, destination: destination, target: target,
                body: body, context: (fixture, state, draft)
            )
        }
    }

    private func assertReopenedNoteRecovery(
        _ id: String, destination: AgentNoteDestination, target: AgentNoteTarget,
        body: String, context: (fixture: OwnerFixture, state: RefusedReceiptState, draft: Data)
    ) async throws {
        let (fixture, state, draft) = context
        let feature = CommandFeature(scope: target.draft)
        let reopened = try await fixture.reopen()
        let stream = try await fixture.startStream(reopened)
        defer { stream.cancel() }
        let reopenedScope = try await reopened.currentScope()
        let reopenedDraft = try await reopened.draft(for: target.draft)
        XCTAssertEqual(reopenedDraft, draft)
        try await assertReceiptLookupKeepsDraft(reopened, commandID: id, target: target, draft: draft, lookups: state.lookups)
        let sameAction = try destination.action(body: body, using: reopened)
        fixture.device.permit()
        let duplicate = try await sameAction.send(using: reopened, scope: reopenedScope, feature: feature)
        XCTAssertEqual(duplicate, .pending(id))
        let recovered = try await OwnerResult.recoverFeature(id, target: target.draft, using: reopened)
        guard case .committed(let recoveredID, let data) = recovered else { return XCTFail("Expected the committed note") }
        XCTAssertEqual(recoveredID, id)
        XCTAssertEqual(data["id"].string, "committed-note")
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
        XCTAssertEqual(fixture.requests("/v1/commands/message_send").count, 1)
        XCTAssertEqual(fixture.requests("/v1/commands/" + id).count, 2)
        XCTAssertEqual(state.committed.values, [id])
        stream.cancel()
        _ = await stream.result
        await reopened.close()
    }

    private func assertReceiptLookupKeepsDraft(
        _ reopened: ChecklistClient, commandID id: String, target: AgentNoteTarget, draft: Data, lookups: Record<Int>
    ) async throws {
        do {
            _ = try await OwnerResult.recoverFeature(id, target: target.draft, using: reopened)
            XCTFail("The first original-ID lookup should fail")
        } catch {
            XCTAssertEqual(lookups.values, [1])
        }
        let stillPending = try await reopened.pendingCommandIDs()
        XCTAssertEqual(stillPending, [id])
        let recoveredDraft = try await reopened.draft(for: target.draft)
        XCTAssertEqual(recoveredDraft, draft)
    }

    private static func routeCommittedNoteWithRefusedReceipt(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
        _ service: ScriptedService, state: RefusedReceiptState
    ) -> Bool {
        switch request.path {
        case "/v1/agents/selected/received":
            agentPage(reply, [], generation: "7")
        case "/v1/commands/message_send":
            guard service.verifiesCommand(request, projectIDInBody: true),
                  let id = request.headers["checklist-command-id"] else { return false }
            state.committed.add(id)
            var envelope: [String: Any] = ["error": ["code": state.code, "details": [:]]]
            if state.code == "RECEIPT_UNAVAILABLE" { envelope["command_id"] = id }
            reply.json(403, envelope, headers: ["Cache-Control": "no-store"])
        case "/v1/projects/p/taxonomy":
            reply.json(503, ["error": ["code": "TEMPORARILY_UNAVAILABLE"]])
        default:
            return routeRefusedReceiptLookup(request, reply, state: state)
        }
        return true
    }

    private static func routeRefusedReceiptLookup(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, state: RefusedReceiptState
    ) -> Bool {
        guard request.method == "GET", let id = state.committed.values.first,
              request.path == "/v1/commands/" + id else { return false }
        if state.lookups.add(1) == 1 {
            reply.json(503, ["error": ["code": "TEMPORARILY_UNAVAILABLE"]])
        } else {
            reply.json(state.code == "FORBIDDEN" ? 200 : 403, OwnerFixture.receipt(id, data: ["id": "committed-note"]))
        }
        return true
    }

    func testCommandScopeDenialStillFencesFeatureAccess() async throws {
        for (code, hasReceipt) in [("SCOPE_DENIED", true), ("SCOPE_DENIED", false),
                                   ("FORBIDDEN", false), ("INVALID_OWNER_PROOF", false)] {
            try await assertScopeDenialFencesFeatureAccess(code: code, hasReceipt: hasReceipt)
        }
    }

    private func assertScopeDenialFencesFeatureAccess(code: String, hasReceipt: Bool) async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            Self.routeScopeDenial(request, reply, code: code, hasReceipt: hasReceipt)
        }
        try await fixture.withSession { scope in
            let client = fixture.client
            let target = AgentNoteTarget(session: "selected", project: "p", ticket: nil)
            let destination = try await AgentNoteDestination.read(client, target: target)
            fixture.device.permit()
            let action = try destination.action(body: "Signed note", using: client)
            let feature = CommandFeature(scope: target.draft)
            if hasReceipt {
                let receipt = try await action.submit(using: client, scope: scope, feature: feature)
                XCTAssertEqual(receipt.outcome, "rejected")
                XCTAssertThrowsError(try OwnerResult(receipt)) {
                    XCTAssertEqual($0 as? ClientError, .refused(status: 403, code: code))
                }
            } else {
                let result = try await action.send(using: client, scope: scope, feature: feature)
                guard case .pending = result else { return XCTFail("Expected an unknown outcome") }
            }
            do {
                _ = try await client.featureCommand(for: target.draft)
                XCTFail("Denied project still allows journal access")
            } catch ClientError.revoked {}
            XCTAssertTrue(fixture.requests("/v1/projects/p/taxonomy").isEmpty)
            let pending = try await client.pendingCommandIDs()
            XCTAssertEqual(pending.count, hasReceipt ? 0 : 1)
        }
    }

    private static func routeScopeDenial(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, code: String, hasReceipt: Bool
    ) -> Bool {
        switch request.path {
        case "/v1/agents/selected/received": agentPage(reply, [], generation: "7")
        case "/v1/commands/message_send":
            if hasReceipt {
                let id = request.headers["checklist-command-id"] ?? ""
                reply.json(403, OwnerFixture.receipt(id, data: [:], code: code))
            } else {
                reply.json(403, ["error": ["code": code, "details": [:]]], headers: ["Cache-Control": "no-store"])
            }
        case "/v1/projects/p/taxonomy":
            reply.json(403, ["error": ["code": "FORBIDDEN", "details": [:]]],
                       headers: ["Cache-Control": "no-store"])
        default: return false
        }
        return true
    }

    func testReceiptMatchesOnlyTheExactRecipientBytes() throws {
        let receipt = try wire(["deliveries": [
            ["recipient_session_id": "health-e\u{301}", "state": "refused"],
            ["recipient_session_id": "health-é", "state": "queued"],
        ]])
        XCTAssertEqual(AgentNoteDestination.evidence(receipt, session: "health-é").map(\.title), ["Queued"])
    }
}
