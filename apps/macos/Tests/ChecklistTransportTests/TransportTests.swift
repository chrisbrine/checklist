import CryptoKit
import Foundation
import Security
import XCTest
@testable import ChecklistTransport

final class TransportTests: XCTestCase, @unchecked Sendable {
    func testCanonicalJSONAndOriginValidation() throws {
        let input = Data(#"{"\u20ac":-0,"a":[1E30,1e-6,"\/"],"😀":4.50,"\ufb33":2e-3}"#.utf8)
        let expected = #"{"a":[1e+30,0.000001,"/"],"€":0,"😀":4.5,"דּ":0.002}"#
        XCTAssertEqual(try CanonicalJSON.encode(input), Data(expected.utf8))
        XCTAssertThrowsError(try CanonicalJSON.encode(Data(#"{"a":1,"\u0061":2}"#.utf8)))
        XCTAssertThrowsError(try CanonicalJSON.encode(Data(#"{"a":"\ud800"}"#.utf8)))
        for wrong in ["http://localhost", "https://u@localhost/", "https://localhost/extra", "https://localhost/?",
                      "https://localhost/#", "https://localhost:0", "https://local%68ost"] {
            XCTAssertThrowsError(try ServerOrigin(wrong))
        }
        XCTAssertEqual(try ServerOrigin("HTTPS://LOCALHOST:443/").description, "https://localhost")
    }

    func testScopedOwnerCommandMatchesServerDigest() async throws {
        // Rust parity/projects.rs uses project-identity and the owner_restores_agent_rule_changes
        // step from fixtures/3A0/rule-switch.json. Its digest is JCS and SHA-256 over the scoped command.
        let project = "project-identity"
        let digest = "51c5a8c5e2ee72fadfe879b44cb7d7fbf22c2b63a87d58df28c364fa904d0b3c"
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        service.install(on: server) { request, reply in
            switch (request.method, request.path) {
            case ("POST", "/v1/command-admissions"):
                reply.json(["command_id": UUID().uuidString.lowercased(),
                            "command_admission": ScriptedService.randomSecret()], headers: ["Cache-Control": "no-store"])
            case ("POST", "/v1/commands/project_settings_save"):
                guard service.verifiesCommand(request, projectIDInBody: true),
                      let id = request.headers["checklist-command-id"] else {
                    reply.json(403, ["error": ["code": "FORBIDDEN"]])
                    return true
                }
                reply.json(["command_id": id, "command_outcome": "succeeded", "data": ["id": project]])
            default: return false
            }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let args = Data(#"{"project_id":"project-identity","policy":{"agent_rule_changes":"allowed"},"expected_revision":8}"#.utf8)
        let intent = OwnerIntent(method: "project_settings_save", target: .init(projectID: project, form: "settings"),
                                 arguments: args, bodyFields: .init(projectID: true))
        device.permit()
        let receipt = try await client.sendOwnerCommand(intent, verifyTarget: {})
        XCTAssertEqual(receipt.outcome, "succeeded")
        let challenge = try XCTUnwrap(server.requests.last { $0.path == "/v1/auth/owner/challenges" })
        XCTAssertEqual(challenge.fields["payload_sha256"] as? String, digest)
        XCTAssertEqual(challenge.fields["project_id"] as? String, project)
        let request = try XCTUnwrap(server.requests.last { $0.path == "/v1/commands/project_settings_save" })
        XCTAssertEqual(request.fields["project_id"] as? String, project)
        await client.close()
    }

    func testScopedOwnerCommandRequiresMatchingBodyProject() throws {
        for (project, args) in [("p", "{}"), ("p", #"{"project_id":null}"#), ("p", #"{"project_id":"q"}"#),
                                ("é", #"{"project_id":"e\u0301"}"#), (nil, #"{"project_id":"p"}"#)] {
            let intent = OwnerIntent(method: "attachment_read", target: .init(projectID: project, form: "lease"),
                                     arguments: Data(args.utf8), bodyFields: .init(projectID: true))
            XCTAssertThrowsError(try intent.parts()) { XCTAssertEqual($0 as? ClientError, .invalidRequest) }
        }
    }

    func testStoredOwnerIntentKeepsLegacyProjectAndPathArguments() throws {
        let stored = Data(#"""
        {"method":"human_request_answer","target":{"projectID":"p","form":"request-1"},
         "arguments":"eyJwcm9qZWN0X2lkIjoicCIsInRhc2tfaWQiOiJ0YXNrIiwiYW5zd2VyIjoic3ludGhldGljIn0=",
         "route":["v1","tasks","task","answer"],"pathArgumentNames":["task_id"],"idInBody":false}
        """#.utf8)
        let intent = try JSONDecoder().decode(OwnerIntent.self, from: stored)
        let parts = try intent.parts()
        XCTAssertEqual(parts.normalized, Data(#"{"answer":"synthetic","project_id":"p","task_id":"task"}"#.utf8))
        XCTAssertEqual(try CanonicalJSON.encode(parts.wire), Data(#"{"answer":"synthetic","project_id":"p"}"#.utf8))
    }

    func testOwnerIntentRejectsByteDistinctBodyProjectAndRoute() throws {
        let target = DraftScope(projectID: "p-é", form: "request")
        let route = ["v1", "tasks", "t-é", "answer"]
        let matching = #"{"project_id":"p-é","task_id":"t-é"}"#
        for (args, selectedRoute, accepted) in [
            (matching, route, true),
            (#"{"project_id":"p-e\u0301","task_id":"t-é"}"#, route, false),
            (matching, ["v1", "tasks", "t-e\u{301}", "answer"], false),
        ] {
            let intent = OwnerIntent(method: "human_request_answer", target: target, arguments: Data(args.utf8),
                                     route: selectedRoute, pathArgumentNames: ["task_id"])
            if accepted { XCTAssertNoThrow(try intent.parts()) }
            else { XCTAssertThrowsError(try intent.parts()) { XCTAssertEqual($0 as? ClientError, .invalidRequest) } }
        }
    }

    func testPairFromCleanProfileAtDefaultAndExplicitOrigins() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let defaultOrigin = try ServerOrigin(ServerOrigin.prefilled)
        for (origin, useProxy) in [(defaultOrigin, true), (server.directOrigin, false)] {
            let vault = MemoryVault()
            let device = SoftwareDevice()
            let service = ScriptedService(origin: origin, fingerprint: device.fingerprint)
            service.install(on: server)
            let client = server.client(origin: origin, useLocalProxy: useProxy, storage: vault, device: device)
            try await pair(client, device: device, service: service)
            let probe = try await client.probe()
            XCTAssertTrue(probe.bound && probe.refreshAvailable)
            XCTAssertEqual(device.signAttempts, 1)
            let paths = server.requests.suffix(4).map(\.path)
            XCTAssertEqual(paths, ["/v1/service", "/v1/auth/owner/pair/challenge", "/v1/auth/owner/pair/finish", "/v1/service"])
            await client.close()
        }
    }

    func testWrongCAHostnameAndCrossOriginRedirectRefused() async throws {
        let server = try LoopbackHTTPS()
        let other = try LoopbackHTTPS()
        defer { server.close(); other.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        service.install(on: server)
        let wrongCA = server.client(roots: [other.certificate], storage: vault, device: device)
        let wrongName = server.client(origin: server.wrongName, storage: vault, device: device)
        await assertError(.trust) { try await wrongCA.probe() }
        await assertError(.trust) { try await wrongName.probe() }
        XCTAssertTrue(server.requests.isEmpty)
        await wrongCA.close()
        await wrongName.close()

        let client = server.client(storage: vault, device: device)
        _ = try await client.probe()
        _ = try await client.pairingFingerprint()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/auth/owner/pair/challenge" else { return false }
            reply.send(307, headers: ["Location": "\(other.directOrigin)/v1/auth/owner/pair/challenge"])
            return true
        }
        await assertError(.invalidResponse) {
            try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        }
        XCTAssertTrue(other.requests.isEmpty)
        XCTAssertEqual(device.signAttempts, 0)
        await client.close()
    }

    func testWrongProofOriginAndInvalidPairingSignatureRefused() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        for wrongOrigin in [true, false] {
            let vault = MemoryVault()
            let device = SoftwareDevice()
            let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
            if wrongOrigin { service.advertiseWrongPairOrigin() }
            else { device.permit(); device.corruptSignature() }
            service.install(on: server)
            let client = server.client(storage: vault, device: device)
            _ = try await client.probe()
            _ = try await client.pairingFingerprint()
            await assertError(wrongOrigin ? .invalidProof : .refused(status: 403, code: "FORBIDDEN")) {
                try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
            }
            XCTAssertEqual(device.signAttempts, wrongOrigin ? 0 : 1)
            let probe = try await client.probe()
            XCTAssertFalse(probe.bound)
            await client.close()
        }
    }

    func testKeychainAndPresenceBoundSingleFlightRefreshAndLoss() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let (keychain, vault) = try makeKeychain()
        defer { retireScratch(keychain) }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        service.install(on: server)
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let account = "binding:" + client.origin.description
        let persisted = try XCTUnwrap(vault.read(account))
        let binding = try JSONDecoder().decode(OwnerBinding.self, from: persisted)
        XCTAssertTrue(binding.refresh?.isOwnerToken("refresh") == true)
        XCTAssertFalse(String(decoding: persisted, as: UTF8.self).contains("owner.access."))
        await client.close()

        let relaunched = server.client(storage: vault, device: device)
        let probe = try await relaunched.probe()
        XCTAssertTrue(probe.bound)
        await assertError(.presenceRequired) { try await relaunched.refresh() }
        XCTAssertTrue(!server.requests.contains { $0.path == "/v1/auth/token/refresh" })
        device.permit()
        async let first: Void = relaunched.refresh()
        async let second: Void = relaunched.refresh()
        _ = try await (first, second)
        XCTAssertEqual(service.refreshCount, 1)
        let updated = try JSONDecoder().decode(OwnerBinding.self, from: XCTUnwrap(vault.read(account)))
        XCTAssertTrue(updated.refresh != binding.refresh)

        service.loseNextRefresh()
        device.permit()
        await assertError(.offline) { try await relaunched.refresh() }
        let afterLoss = try await relaunched.probe()
        XCTAssertFalse(afterLoss.refreshAvailable)
        await assertError(.pairingRequired) { try await relaunched.refresh() }
        device.permit()
        try await relaunched.reauthenticate()
        let renewed = try await relaunched.probe()
        XCTAssertTrue(renewed.refreshAvailable)
        XCTAssertEqual(service.refreshCount, 2)
        await relaunched.close()
    }

    func testLostReplyRecoversCommitAndRetriesOnlySameAdmission() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let attempts = Record<Bool>()
        let records = Record<(id: String, admission: String)>()
        let admitted = Record<(id: String, admission: String)>()
        let committed = Record<String>()
        service.install(on: server) { request, reply in
            switch (request.method, request.path) {
            case ("POST", "/v1/command-admissions"):
                let issued = (id: UUID().uuidString.lowercased(), admission: ScriptedService.randomSecret())
                _ = admitted.add(issued)
                reply.json(["command_id": issued.id, "command_admission": issued.admission],
                           headers: ["Cache-Control": "no-store"])
            case ("POST", "/v1/commands/human_request_answer"):
                let id = request.headers["checklist-command-id"] ?? ""
                let proof = request.headers["checklist-command-admission"] ?? ""
                _ = records.add((id, proof))
                let savedByClient = vault.readAllJournals().contains { $0.range(of: Data(proof.utf8)) != nil }
                let valid = admitted.values.contains { $0 == (id, proof) } && service.verifiesCommand(request) && savedByClient
                guard valid else { reply.json(403, ["error": ["code": "FORBIDDEN"]]); return true }
                let attempt = attempts.add(valid)
                if attempt == 1 { _ = committed.add(id); reply.drop() }
                else if attempt == 2 { reply.drop() }
                else { _ = committed.add(id); reply.json(Self.receipt(id)) }
            case ("GET", "/v1/commands/\(committed.values.first ?? "")"):
                reply.json(Self.receipt(committed.values[0]))
            case ("GET", _) where request.path.hasPrefix("/v1/commands/"):
                reply.json(404, ["error": ["code": "NOT_FOUND"]])
            default: return false
            }
            return true
        }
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
        XCTAssertEqual(admitted.values.count, 3)
        XCTAssertEqual(attempts.values.count, 3)
        XCTAssertTrue(records.values[1] == records.values[2])
        let pending = try await client.pendingCommandIDs()
        XCTAssertTrue(pending.isEmpty)
        await client.close()
    }

    private func overlappingSend(client: ChecklistClient, intent: OwnerIntent) async throws -> String {
        let checks = Record<Bool>()
        let resume = Record<Bool>()
        let competing = Task {
            try await client.sendOwnerCommand(intent) {
                if checks.add(true) == 2 { try await self.waitFor { !resume.values.isEmpty } }
            }
        }
        defer { competing.cancel() }
        try await waitFor { checks.values.count == 2 }
        let secondID = try await unknown { try await client.sendOwnerCommand(intent, verifyTarget: {}) }
        _ = resume.add(true)
        await assertError(.outcomeUnknown(secondID)) { try await competing.value }
        return secondID
    }

    func testUnsentOwnerCommandReleasesFormAfterPresenceOrRevisionRefusal() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let revisions = Record<Int>()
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
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }

        await assertError(.presenceRequired) {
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

    func testETagsAreIsolatedByQueryGenerationIncarnationAndNoStore() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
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
        await assertError(.pairingRequired) { try await client.read(a) }
        let displayedReplacement = try await client.unpairedServiceIdentity()
        _ = try await client.acceptReplacement(confirmed: displayedReplacement)
        try await pair(client, device: device, service: replacement)
        _ = try await client.read(a)
        XCTAssertEqual(observed.values.last, false)
        await client.close()
    }

    func testPlainTextRequiresCompleteUncachedUTF8WithinServerLimit() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let path = "/v1/agents/session/received"
        let text = "\u{feff}**literal** café\n"
        service.install(on: server) { request, reply in
            guard request.path == path else { return false }
            var headers = ["Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store",
                           "ETag": "\"1-\(String(repeating: "a", count: 64))\""]
            var status = 200
            var bytes = Data(text.utf8)
            switch request.query {
            case "mode=cache": headers["Cache-Control"] = "private, no-cache"
            case "mode=no-charset": headers["Content-Type"] = "text/plain"
            case "mode=wrong-charset": headers["Content-Type"] = "text/plain; charset=iso-8859-1"
            case "mode=wrong-mime": headers["Content-Type"] = "text/html; charset=utf-8"
            case "mode=invalid-utf8": bytes = Data([0xc3, 0x28])
            case "mode=partial": status = 206
            case "mode=oversize": bytes = Data(repeating: 0x61, count: 8 * 1024 * 1024 + 1)
            default: break
            }
            reply.send(status, bytes: bytes, headers: headers)
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        func query(_ mode: String) -> ProjectionQuery {
            .init(["v1", "agents", "session", "received"], arguments: [.init(name: "mode", value: mode)],
                  projectID: "p", scopeGeneration: "1")
        }
        for _ in 0..<2 {
            let body = try await client.readPlainText(query("valid"))
            XCTAssertTrue(body.utf8.elementsEqual(text.utf8))
        }
        for mode in ["cache", "no-charset", "wrong-charset", "wrong-mime", "invalid-utf8", "partial"] {
            await assertError(.invalidResponse) { try await client.readPlainText(query(mode)) }
        }
        await assertError(.responseTooLarge) { try await client.readPlainText(query("oversize")) }
        let requests = server.requests.filter { $0.path == path }
        XCTAssertEqual(requests.count, 9)
        XCTAssertTrue(requests.allSatisfy {
            $0.headers["accept"] == "text/plain" && $0.headers["if-none-match"] == nil &&
                $0.headers["authorization"]?.hasPrefix("Bearer ") == true
        })
        await client.close()
    }

    func testPlainTextCancellationAndScopedRevocationFenceReads() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let streams = Record<LoopbackHTTPS.Reply>()
        let bodies = Record<LoopbackHTTPS.Reply>()
        service.install(on: server) { request, reply in
            switch request.path {
            case "/v1/events":
                reply.stream()
                reply.write(ActivityFrame.ready("ready"))
                streams.add(reply)
            case "/v1/agents/session/received": bodies.add(reply)
            default: return false
            }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let query = ProjectionQuery(["v1", "agents", "session", "received"], projectID: "p", scopeGeneration: "1")
        let canceled = Task { try await client.readPlainText(query) }
        defer { canceled.cancel() }
        try await waitFor { bodies.values.count == 1 }
        canceled.cancel()
        do {
            _ = try await canceled.value
            XCTFail("A canceled read returned a result")
        } catch is CancellationError { }

        let revoked = Task { try await client.readPlainText(query) }
        defer { revoked.cancel() }
        try await waitFor { bodies.values.count == 2 }
        try XCTUnwrap(streams.values.first).write(ActivityFrame.change("revoked", cursor: "revoked", project: "p",
                                                                      kind: "grant_revoked"))
        do {
            _ = try await revoked.value
            XCTFail("A revoked read returned a result")
        } catch is CancellationError { }
        await assertError(.revoked) { try await client.readPlainText(query) }
        XCTAssertEqual(bodies.values.count, 2)
        await client.close()
    }

    func live(_ client: ChecklistClient) async throws -> Task<Void, Error> {
        let statuses = Record<StreamStatus>()
        let task = Task { try await client.watch(apply: { _, _, _ in }, status: { _ = statuses.add($0) }) }
        let deadline = ContinuousClock.now + .seconds(6)
        while !statuses.values.contains(.current) && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(20))
        }
        if !statuses.values.contains(.current) {
            task.cancel()
            XCTFail("Stream never became current")
            throw ClientError.offline
        }
        return task
    }

    func waitFor(_ condition: @escaping () -> Bool, line: UInt = #line) async throws {
        let deadline = ContinuousClock.now + .seconds(6)
        while !condition() {
            guard ContinuousClock.now < deadline else {
                XCTFail("Timed out waiting for the stream", line: line)
                throw ClientError.offline
            }
            try await Task.sleep(for: .milliseconds(20))
        }
    }

    func pair(_ client: ChecklistClient, device: SoftwareDevice, service: ScriptedService) async throws {
        let probe = try await client.probe()
        XCTAssertFalse(probe.bound)
        XCTAssertEqual(probe.service.serverID, service.serverID)
        let fingerprint = try await client.pairingFingerprint()
        XCTAssertEqual(fingerprint, device.fingerprint)
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
    }

    func assertError<T>(_ expected: ClientError, _ work: () async throws -> T) async {
        do { _ = try await work(); XCTFail("Expected a refusal") }
        catch { XCTAssertEqual(error as? ClientError, expected) }
    }

    private func unknown(_ work: () async throws -> CommandReceipt) async throws -> String {
        do { _ = try await work() }
        catch ClientError.outcomeUnknown(let id) { return id }
        XCTFail("Expected an unknown command outcome")
        throw ClientError.invalidResponse
    }

    nonisolated private static func receipt(_ id: String) -> [String: Any] {
        ["command_id": id, "command_outcome": "committed", "data": ["answered": true]]
    }

    func intent(_ form: String, revision: Int = 1) -> OwnerIntent {
        OwnerIntent(method: "human_request_answer", target: .init(projectID: "p", form: form),
                    arguments: Data("{\"answer\":\"synthetic\",\"expected_revision\":\(revision)}".utf8))
    }

    private func makeKeychain() throws -> (URL, FixtureKeychain) {
        let folder = try makeScratch("test-keychain")
        let path = folder.appendingPathComponent("fixture.keychain")
        let password = ScriptedService.randomSecret()
        var created: SecKeychain?
        let status = path.path.withCString { path in
            password.withCString { bytes in
                SecKeychainCreate(path, UInt32(password.utf8.count), bytes, false, nil, &created)
            }
        }
        guard status == errSecSuccess, let created else {
            retireScratch(folder)
            throw ClientError.keychain(status)
        }
        return (folder, FixtureKeychain(created))
    }

    func makeScratch(_ prefix: String) throws -> URL {
        let package = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent()
        let folder = package.appendingPathComponent(".build/\(prefix)-\(UUID())")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        return folder
    }

    func retireScratch(_ folder: URL) {
        let trash = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".Trash", isDirectory: true)
        do { try FileManager.default.moveItem(at: folder, to: trash.appendingPathComponent(folder.lastPathComponent)) }
        catch { XCTFail("Disposable test input could not be moved to Trash") }
    }
}
