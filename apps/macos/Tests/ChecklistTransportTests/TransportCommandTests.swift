@testable import ChecklistTestFixtures
import CryptoKit
import XCTest
@testable import ChecklistTransport

private struct LostReplyState: Sendable {
    let attempts = Record<Bool>()
    let records = Record<(id: String, admission: String)>()
    let admitted = Record<(id: String, admission: String)>()
    let committed = Record<String>()
}

extension TransportTests {
    func testLostReplyRecoversCommitAndRetriesOnlySameAdmission() async throws {
        let (server, vault, device, service) = try makeTransportHarness()
        defer { server.close() }
        let state = LostReplyState()
        installLostReplyFixture(service: service, on: server, vault: vault, state: state)
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let first = intent("request-1")
        let second = intent("request-2")
        device.permit(4)
        let firstID = try await unknown { try await client.sendOwnerCommand(first, verifyTarget: {}) }
        let receipt = try await client.recoverCommand(firstID)
        XCTAssertEqual(receipt?.outcome, "committed")

        let secondID = try await overlappingSend(client: client, intent: second)
        let retry = try await client.retryOwnerCommand(secondID, verifyTarget: {})
        XCTAssertEqual(retry.id, secondID)
        XCTAssertEqual(retry.outcome, "committed")
        XCTAssertEqual(state.admitted.values.count, 3)
        XCTAssertEqual(state.attempts.values.count, 3)
        XCTAssertTrue(state.records.values[1] == state.records.values[2])
        let pending = try await client.pendingCommandIDs()
        XCTAssertTrue(pending.isEmpty)
        await client.close()
    }

    private func installLostReplyFixture(
        service: ScriptedService, on server: LoopbackHTTPS, vault: MemoryVault, state: LostReplyState
    ) {
        service.install(on: server) { request, reply in
            switch (request.method, request.path) {
            case ("POST", "/v1/command-admissions"):
                let issued = (id: UUID().uuidString.lowercased(), admission: ScriptedService.randomSecret())
                _ = state.admitted.add(issued)
                reply.json(["command_id": issued.id, "command_admission": issued.admission],
                           headers: ["Cache-Control": "no-store"])
            case ("POST", "/v1/commands/human_request_answer"):
                Self.handleLostReplyAnswer(request, reply, service: service, vault: vault, state: state)
            case ("GET", "/v1/commands/\(state.committed.values.first ?? "")"):
                reply.json(Self.receipt(state.committed.values[0]))
            case ("GET", _) where request.path.hasPrefix("/v1/commands/"):
                reply.json(404, ["error": ["code": "NOT_FOUND"]])
            default: return false
            }
            return true
        }
    }

    private static func handleLostReplyAnswer(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
        service: ScriptedService, vault: MemoryVault, state: LostReplyState
    ) {
        let id = request.headers["checklist-command-id"] ?? ""
        let proof = request.headers["checklist-command-admission"] ?? ""
        _ = state.records.add((id, proof))
        let savedByClient = vault.readAllJournals().contains { $0.range(of: Data(proof.utf8)) != nil }
        let valid = state.admitted.values.contains { $0 == (id, proof) } && service.verifiesCommand(request) && savedByClient
        guard valid else { reply.json(403, ["error": ["code": "FORBIDDEN"]]); return }
        let attempt = state.attempts.add(valid)
        if attempt == 1 { _ = state.committed.add(id); reply.drop() }
        else if attempt == 2 { reply.drop() }
        else { _ = state.committed.add(id); reply.json(receipt(id)) }
    }

    private func overlappingSend(client: ChecklistClient, intent: OwnerIntent) async throws -> String {
        let checks = Record<Bool>()
        let resume = Record<Bool>()
        let competing = Task {
            try await client.sendOwnerCommand(intent) {
                try await self.pauseSecondVerify(checks: checks, resume: resume)
            }
        }
        defer { competing.cancel() }
        try await waitFor { checks.values.count == 2 }
        let secondID = try await unknown { try await client.sendOwnerCommand(intent, verifyTarget: {}) }
        _ = resume.add(true)
        await assertError(.outcomeUnknown(secondID)) { try await competing.value }
        return secondID
    }

    private func pauseSecondVerify(checks: Record<Bool>, resume: Record<Bool>) async throws {
        guard checks.add(true) == 2 else { return }
        try await waitFor { !resume.values.isEmpty }
    }

    func testUnsentOwnerCommandReleasesFormAfterPresenceOrRevisionRefusal() async throws {
        let (server, vault, device, service) = try makeTransportHarness()
        defer { server.close() }
        let revisions = Record<Int>()
        installUnsentCommandFixture(service: service, on: server, revisions: revisions)
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }

        await assertError(.signingUnavailable) {
            try await client.sendOwnerCommand(intent("presence"), verifyTarget: {})
        }
        let checks = Record<Bool>()
        device.permit()
        await assertError(.stale) {
            try await client.sendOwnerCommand(intent("revision")) {
                if checks.add(true) == 2 { throw ClientError.stale }
            }
        }
        let pending = try await client.pendingCommandIDs()
        XCTAssertTrue(pending.isEmpty, "Local refusals must leave no pending command")
        XCTAssertTrue(revisions.values.isEmpty)

        device.permit(2)
        for form in ["presence", "revision"] {
            do {
                let receipt = try await client.sendOwnerCommand(intent(form, revision: 2), verifyTarget: {})
                XCTAssertEqual(receipt.outcome, "committed")
            } catch {
                XCTFail("A freshly reviewed intent was refused for \(form)")
            }
        }
        XCTAssertEqual(revisions.values, [2, 2])
        await client.close()
    }

    private func installUnsentCommandFixture(
        service: ScriptedService, on server: LoopbackHTTPS, revisions: Record<Int>
    ) {
        service.install(on: server) { request, reply in
            switch (request.method, request.path) {
            case ("POST", "/v1/command-admissions"):
                reply.json(["command_id": UUID().uuidString.lowercased(),
                            "command_admission": ScriptedService.randomSecret()], headers: ["Cache-Control": "no-store"])
            case ("POST", "/v1/commands/human_request_answer"):
                guard service.verifiesCommand(request), let revision = request.fields["expected_revision"] as? Int,
                      let id = request.headers["checklist-command-id"]
                else { reply.json(403, ["error": ["code": "FORBIDDEN"]]); return true }
                _ = revisions.add(revision)
                reply.json(Self.receipt(id))
            default: return false
            }
            return true
        }
    }

    func testETagsAreIsolatedByQueryGenerationIncarnationAndNoStore() async throws {
        let (server, vault, device, service) = try makeTransportHarness()
        defer { server.close() }
        let observed = Record<Bool>()
        let tag = "\"1-\(String(repeating: "a", count: 64))\""
        let get: ScriptedService.Extra = { request, reply in
            guard request.path == "/v1/projects/p/tickets" else { return false }
            let conditional = request.headers["if-none-match"]
            _ = observed.add(conditional == tag)
            if conditional != nil && request.query != "mode=protected" {
                reply.send(304, headers: ["ETag": tag, "Cache-Control": "private, no-cache"])
            } else {
                let policy = request.query == "mode=protected" ? "no-store" : "private, no-cache"
                reply.json(["data": ["revision": 1]], headers: ["ETag": tag, "Cache-Control": policy])
            }
            return true
        }
        service.install(on: server, extra: get)
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let path = ["v1", "projects", "p", "tickets"]
        let a = ProjectionQuery(path, arguments: [.init(name: "mode", value: "a")], projectID: "p", scopeGeneration: "1")
        let b = ProjectionQuery(path, arguments: [.init(name: "mode", value: "b")], projectID: "p", scopeGeneration: "1")
        let newGrant = ProjectionQuery(path, arguments: a.arguments, projectID: "p", scopeGeneration: "2")
        let protected = ProjectionQuery(path, arguments: [.init(name: "mode", value: "protected")],
                                        projectID: "p", scopeGeneration: "2")
        for query in [a, a, b, newGrant, newGrant, protected, protected] { _ = try await client.read(query) }
        XCTAssertEqual(observed.values, [false, true, false, false, true, false, false])

        let replacement = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint,
                                          serverID: service.serverID)
        replacement.install(on: server, extra: get)
        await assertError(.identityChanged) { try await client.probe() }
        await assertError(.stale) { try await client.read(a) }
        let relaunched = server.client(storage: vault, device: device)
        await assertError(.identityChanged) { try await relaunched.probe() }
        await relaunched.close()
        let displayedReplacement = try await client.unpairedServiceIdentity()
        _ = try await client.acceptReplacement(confirmed: displayedReplacement)
        try await pair(client, device: device, service: replacement)
        _ = try await client.read(a)
        XCTAssertEqual(observed.values.last, false)
        await client.close()
    }
}
