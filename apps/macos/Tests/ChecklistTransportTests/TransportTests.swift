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
                                 arguments: args, projectIDInBody: true)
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
                                     arguments: Data(args.utf8), projectIDInBody: true)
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

        let checks = Record<Bool>()
        let resume = Record<Bool>()
        let competing = Task {
            try await client.sendOwnerCommand(second) {
                if checks.add(true) == 2 { try await self.waitFor { !resume.values.isEmpty } }
            }
        }
        defer { competing.cancel() }
        try await waitFor { checks.values.count == 2 }
        let secondID = try await unknown { try await client.sendOwnerCommand(second, verifyTarget: {}) }
        _ = resume.add(true)
        await assertError(.outcomeUnknown(secondID)) { try await competing.value }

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

    func testTransferRevocationDiscardsPartialBytesAndRefusesRedirects() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let stream = Record<LoopbackHTTPS.Reply>()
        let bytes = Data("synthetic preview".utf8)
        let scopedHeaders = Record<Bool>()
        service.install(on: server) { request, reply in
            switch request.path {
            case "/v1/events":
                reply.stream()
                _ = stream.add(reply)
                reply.write(ActivityFrame.ready("initial-frontier"))
            case "/checklist-managed/projects/p/document":
                _ = scopedHeaders.add(request.headers["authorization"] == nil && request.headers["cookie"] == nil)
                reply.send(200, bytes: bytes, headers: ["Cache-Control": "no-store"])
            case "/checklist-managed/projects/p/redirect":
                reply.send(307, headers: ["Location": "\(server.directOrigin)/checklist-managed/projects/p/document?grant=test"])
            case "/checklist-managed/projects/p/partial":
                _ = scopedHeaders.add(request.headers["authorization"] == nil && request.headers["cookie"] == nil)
                reply.start(200, headers: ["Cache-Control": "no-store", "Content-Length": String(bytes.count)])
                reply.write(Data(bytes.prefix(3)))
                stream.values.last?.write(ActivityFrame.change("revoked", cursor: "grant-fence", project: "p", kind: "grant_revoked"))
            default: return false
            }
            return true
        }
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let scope = try await client.currentScope()
        func grant(_ name: String) -> TransferGrant {
            TransferGrant(
                url: URL(string: "\(server.directOrigin)/checklist-managed/projects/p/\(name)?grant=test")!,
                scope: scope, projectID: "p", bytes: Int64(bytes.count), sha256: bytes.sha256,
                expiresAt: Date().addingTimeInterval(60), headers: ["x-checklist-grant": UUID().uuidString.lowercased()]
            )
        }
        let whole = try await client.downloadPreview(grant("document"))
        XCTAssertEqual(whole, bytes)
        let redirect = grant("redirect")
        await assertError(.invalidResponse) { try await client.downloadPreview(redirect) }
        let partial = grant("partial")
        await assertError(.revoked) { try await client.downloadPreview(partial) }
        XCTAssertEqual(scopedHeaders.values, [true, true])
        await client.close()
    }

    func testTransferSendsServerGrantAndRefusesInvalidHeadersBeforeSending() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        // Match the ranged GET in the server signer's exact_headers_are_signed test.
        let path = "/checklist-managed/projects/p/shared/file/s/v1/abc"
        let query = "X-Amz-SignedHeaders=host%3Brange%3Bx-checklist-grant"
        let grantID = "01234567-89ab-4cde-8f01-23456789abcd"
        let range = "bytes=2-4"
        let bytes = Data("cde".utf8)
        let requests = Record<Bool>()
        service.install(on: server) { request, reply in
            guard request.path == path else { return false }
            requests.add(request.method == "GET" && request.query == query &&
                         request.headers["x-checklist-grant"] == grantID && request.headers["range"] == range &&
                         request.headers["cache-control"] == "no-store")
            reply.send(206, bytes: bytes, headers: ["Content-Range": "bytes 2-4/6", "Cache-Control": "no-store"])
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let scope = try await client.currentScope()
        let url = try XCTUnwrap(URL(string: "\(server.directOrigin)\(path)?\(query)"))
        func grant(_ headers: [String: String]) -> TransferGrant {
            TransferGrant(url: url, scope: scope, projectID: "p", bytes: 3, sha256: bytes.sha256,
                          expiresAt: Date().addingTimeInterval(60), headers: headers, range: 2..<5, objectBytes: 6)
        }

        let received = try await client.downloadPreview(grant(["range": range, "x-checklist-grant": grantID]))
        XCTAssertEqual(received, bytes)

        for unexpected in [
            ["range": range],
            ["range": range, "x-checklist-grant": grantID, "x-checklist-extra": "unexpected"],
            ["range": range, "x-checklist-grant": grantID.uppercased()],
            ["range": range, "x-checklist-grant": grantID, "X-Checklist-Grant": grantID],
            ["range": range, "X-Chec\u{212A}list-Grant": grantID],
            ["range": range, "X-Checklist-Ｇrant": grantID],
            ["Range\u{00A0}": range, "x-checklist-grant": grantID],
            ["Range:": range, "x-checklist-grant": grantID],
        ] {
            XCTAssertThrowsError(try grant(unexpected).request("GET")) { error in
                XCTAssertEqual(error as? ClientError, .invalidRequest)
            }
            await assertError(.invalidRequest) { try await client.downloadPreview(grant(unexpected)) }
        }
        XCTAssertEqual(requests.values, [true])
        await client.close()
    }

    func testUploadUsesExactLengthAndRangeSubstitutionIsRefused() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let bytes = Data("synthetic upload".utf8)
        let checksum = Data(SHA256.hash(data: bytes)).base64EncodedString()
        let query = "X-Amz-SignedHeaders=content-length%3Bhost%3Bx-amz-checksum-sha256%3Bx-checklist-grant"
        let grantID = UUID().uuidString.lowercased()
        let transmissions = Record<Bool>()
        service.install(on: server) { request, reply in
            switch request.path {
            case "/checklist-managed/staging/upload/document":
                let exact = request.method == "PUT" && request.query == query && request.body == bytes &&
                    request.headers["content-length"] == String(bytes.count) &&
                    request.headers["x-amz-checksum-sha256"] == checksum &&
                    request.headers["x-checklist-grant"] == grantID &&
                    request.headers["transfer-encoding"] == nil && request.headers["authorization"] == nil
                _ = transmissions.add(exact)
                reply.send(exact ? 200 : 403, headers: ["Cache-Control": "no-store"])
            case "/checklist-managed/projects/p/document":
                guard request.headers["range"] == "bytes=0-2", request.headers["authorization"] == nil else {
                    reply.send(403)
                    return true
                }
                let ranged = request.query == "grant=ranged"
                reply.send(ranged ? 206 : 200, bytes: Data(bytes.prefix(3)),
                           headers: ["Cache-Control": "no-store", "Content-Range": "bytes 0-2/\(bytes.count)"])
            default: return false
            }
            return true
        }
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let watching = try await live(client)
        defer { watching.cancel() }
        let scope = try await client.currentScope()
        let folder = try makeScratch("test-transfer")
        defer { retireScratch(folder) }
        let file = folder.appendingPathComponent("upload")
        try bytes.write(to: file)
        let expiry = Date().addingTimeInterval(30)
        let url = try XCTUnwrap(URL(string: "\(server.directOrigin)/checklist-managed/staging/upload/document?\(query)"))
        func upload(_ headers: [String: String]) -> TransferGrant {
            TransferGrant(url: url, scope: scope, projectID: "p", bytes: Int64(bytes.count), sha256: bytes.sha256,
                          expiresAt: expiry, headers: headers)
        }
        var uploadHeaders = ["content-length": String(bytes.count), "x-checklist-grant": grantID]
        await assertError(.invalidRequest) { try await client.upload(file, with: upload(uploadHeaders)) }
        XCTAssertTrue(transmissions.values.isEmpty)

        uploadHeaders["x-amz-checksum-sha256"] = checksum
        try await client.upload(file, with: upload(uploadHeaders))
        XCTAssertEqual(transmissions.values, [true])

        func range(_ grant: String) -> TransferGrant {
            TransferGrant(
                url: URL(string: "\(server.directOrigin)/checklist-managed/projects/p/document?grant=\(grant)")!,
                scope: scope, projectID: "p", bytes: 3, sha256: Data(bytes.prefix(3)).sha256,
                expiresAt: expiry, headers: ["Range": "bytes=0-2", "x-checklist-grant": grantID],
                range: 0..<3, objectBytes: Int64(bytes.count)
            )
        }
        let ranged = try await client.downloadPreview(range("ranged"))
        XCTAssertEqual(ranged, Data(bytes.prefix(3)))
        await assertError(.integrity) { try await client.downloadPreview(range("substitution")) }
        await client.close()
    }

    func testUnreconciledChangeDoesNotAdvanceStreamCursor() async throws {
        try await checkUnreconciledCursor(reconciliationLimit: .seconds(90)) {
            throw ClientError.offline
        }
    }

    func testReconciliationTimeoutDoesNotAdvanceStreamCursor() async throws {
        try await checkUnreconciledCursor(reconciliationLimit: .milliseconds(100)) {
            try await Task.sleep(for: .seconds(3))
            XCTFail("Reconciliation should have been cancelled at its deadline")
        }
    }

    func testExpiredReplayWaitsBeforeReconnectingFromAppliedCursor() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let opened = Record<String>()
        let streams = Record<LoopbackHTTPS.Reply>()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/events" else { return false }
            let attempt = opened.add(request.headers["last-event-id"] ?? request.query ?? "")
            reply.stream()
            if attempt == 1 {
                reply.write(ActivityFrame.ready("before-stall"))
                streams.add(reply)
            } else {
                reply.write(ActivityFrame.change("stalled", cursor: "replayed", project: "p") + ActivityFrame.ready("replayed"))
            }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let statuses = Record<StreamStatus>()
        let held = ReconciliationHold()
        let callbacks = Record<String>()
        let publication = Record<String>()
        let cancellationOnReturn = Record<Bool>()
        let watch = Task {
            try await client.watch(silenceLimit: .seconds(30), reconciliationLimit: .milliseconds(100)) {
                bootstrap, changes, generation in
                if bootstrap != nil { try generation.publish { publication.add("boot") } }
                guard let change = changes.first else { return }
                callbacks.add(change.id)
                defer { cancellationOnReturn.add(Task.isCancelled) }
                await held.wait()
                // A separate task can reach the publication guard even without inherited cancellation.
                await Task {
                    XCTAssertFalse(Task.isCancelled)
                    try? generation.publish { publication.add(change.id) }
                }.value
            } status: { phase in
                statuses.add(phase)
            }
        }
        defer {
            watch.cancel()
            Task { await held.release() }
        }
        try await waitFor { !streams.values.isEmpty && statuses.values.contains(.current) }
        let initiallyLive = await client.live
        XCTAssertTrue(initiallyLive)
        streams.values[0].write(ActivityFrame.change("stalled", cursor: "must-not-resume", project: "p"))
        try await waitFor { statuses.values.contains(.stale) }
        // Allow two retries at the maximum original jitter while the callback is still suspended.
        try await Task.sleep(for: .milliseconds(4750))
        XCTAssertEqual(callbacks.values, ["stalled"])
        XCTAssertEqual(opened.values, ["cursor=boot"])
        XCTAssertEqual(statuses.values.last, .waitingForReconciliation)
        let liveWhileWaiting = await client.live
        XCTAssertFalse(liveWhileWaiting)
        await assertError(.stale) { try await client.sendOwnerCommand(intent("during-reconciliation"), verifyTarget: {}) }
        XCTAssertTrue(cancellationOnReturn.values.isEmpty)

        await held.release()
        try await waitFor { statuses.values.filter { $0 == .current }.count == 2 }
        let liveAfterResume = await client.live
        XCTAssertTrue(liveAfterResume)
        XCTAssertEqual(cancellationOnReturn.values, [true, false])
        XCTAssertEqual(publication.values, ["boot", "stalled"])
        XCTAssertEqual(opened.values, ["cursor=boot", "before-stall"])
    }

    func testExpiredBootstrapKeepsOneCallbackAcrossWatchRestarts() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let requests = Record<String>()
        service.install(on: server) { request, _ in
            if ["/v1/workspace/bootstrap", "/v1/events"].contains(request.path) { requests.add(request.path) }
            return false
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let held = ReconciliationHold()
        let bootstraps = Record<String>()
        let statuses = Record<StreamStatus>()
        let departures = Record<Bool>()
        func startWatch() -> Task<Void, Error> {
            Task {
                defer { departures.add(true) }
                try await client.watch(silenceLimit: .seconds(30), reconciliationLimit: .milliseconds(100)) {
                    bootstrap, _, _ in
                    guard let bootstrap else { return }
                    bootstraps.add(bootstrap.cursor)
                    await held.wait()
                } status: { statuses.add($0) }
            }
        }
        var watch = startWatch()
        defer {
            watch.cancel()
            Task { await held.release() }
        }
        for restart in 1...3 {
            try await waitFor { statuses.values.filter { $0 == .waitingForReconciliation }.count == restart }
            watch.cancel()
            try await waitFor { departures.values.count == restart }
            watch = startWatch()
        }
        try await waitFor { statuses.values.filter { $0 == .waitingForReconciliation }.count == 4 }
        XCTAssertEqual(bootstraps.values, ["boot"])
        XCTAssertEqual(requests.values, ["/v1/workspace/bootstrap"])
        let liveWhileWaiting = await client.live
        XCTAssertFalse(liveWhileWaiting)

        await held.release()
        try await waitFor { statuses.values.last == .current }
        XCTAssertEqual(bootstraps.values, ["boot", "boot"])
        XCTAssertEqual(requests.values, ["/v1/workspace/bootstrap", "/v1/workspace/bootstrap", "/v1/events"])
    }

    func testReconciliationPublicationAndExpirationHaveOneOrder() throws {
        let generation = ReconciliationGeneration(limit: .seconds(10))
        let attempted = DispatchSemaphore(value: 0)
        let expired = DispatchSemaphore(value: 0)
        let order = Record<String>()
        var expiryWonBeforeCommit = false
        try generation.publish {
            // This hook runs at the old check-to-commit gap, just before the state update.
            DispatchQueue.global().async {
                attempted.signal()
                _ = generation.finish()
                order.add("expired")
                expired.signal()
            }
            XCTAssertEqual(attempted.wait(timeout: .now() + .seconds(2)), .success)
            expiryWonBeforeCommit = expired.wait(timeout: .now() + .milliseconds(250)) == .success
            order.add("committed")
        }
        if !expiryWonBeforeCommit {
            XCTAssertEqual(expired.wait(timeout: .now() + .seconds(2)), .success)
        }
        XCTAssertEqual(order.values, ["committed", "expired"])
        XCTAssertThrowsError(try generation.publish { order.add("late commit") }) {
            XCTAssertEqual($0 as? ClientError, .stale)
        }
        XCTAssertEqual(order.values, ["committed", "expired"])
    }

    private actor ReconciliationHold {
        private var waiting: [CheckedContinuation<Void, Never>] = []
        private var released = false

        func wait() async {
            guard !released else { return }
            await withCheckedContinuation { waiting.append($0) }
        }

        func release() {
            released = true
            for callback in waiting { callback.resume() }
            waiting.removeAll()
        }
    }

    private func checkUnreconciledCursor(
        reconciliationLimit: Duration, reconcile: @escaping @Sendable () async throws -> Void
    ) async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let opened = Record<String>()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/events" else { return false }
            if opened.add(request.headers["last-event-id"] ?? request.query ?? "") == 1 {
                reply.stream()
                reply.write(ActivityFrame.change("unapplied", cursor: "must-not-resume", project: "p"))
            } else {
                reply.json(401, ["error": ["code": "UNAUTHENTICATED"]])
            }
            return true
        }
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let statuses = Record<StreamStatus>()
        let callbacks = Record<String>()
        let thrown: (any Error)?
        do {
            try await client.watch(silenceLimit: .seconds(2), reconciliationLimit: reconciliationLimit) { _, changes, _ in
                guard !changes.isEmpty else { return }
                for change in changes { callbacks.add(change.id) }
                try await reconcile()
            } status: { _ = statuses.add($0) }
            thrown = nil
        } catch {
            thrown = error
        }
        let phases = statuses.values
        let diagnostic = "Watch error: \(String(reflecting: thrown)). Last phase: \(String(describing: phases.last))."
        XCTAssertEqual(thrown as? ClientError, .pairingRequired, diagnostic)
        XCTAssertEqual(callbacks.values, ["unapplied"], diagnostic)
        XCTAssertEqual(opened.values, ["cursor=boot", "cursor=boot"], diagnostic)
        XCTAssertTrue(phases.contains(.stale), diagnostic)
        XCTAssertEqual(phases.last, .authenticationRequired, diagnostic)
        await client.close()
    }

    func testNullEntityReplayInvalidatesOwnerAndProjectScopesBeforeReady() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let tag = "\"1-\(String(repeating: "a", count: 64))\""
        let queries = [
            ProjectionQuery(["v1", "backups"]),
            ProjectionQuery(["v1", "projects", "p", "tickets"], projectID: "p", scopeGeneration: "1"),
            ProjectionQuery(["v1", "projects", "other", "tickets"], projectID: "other", scopeGeneration: "1"),
        ]
        let conditionalReads = Record<Bool>()
        let opened = Record<Bool>()
        service.install(on: server) { request, reply in
            if queries.contains(where: { "/" + $0.path.joined(separator: "/") == request.path }) {
                let conditional = request.headers["if-none-match"] == tag
                _ = conditionalReads.add(conditional)
                if conditional { reply.send(304, headers: ["ETag": tag]) }
                else { reply.json(["data": [:]], headers: ["ETag": tag]) }
                return true
            }
            guard request.path == "/v1/events" else { return false }
            if opened.add(true) == 1 {
                reply.stream()
                reply.write(ActivityFrame.change("backup", cursor: "backup-cursor", project: nil, entityID: nil,
                                                 entityKind: nil, revision: nil, kind: "backup_created") +
                            ActivityFrame.change("project", cursor: "project-cursor", project: "p", entityID: nil,
                                                 entityKind: nil, revision: nil, kind: "backup_created", occurredAt: nil) +
                            ActivityFrame.checkpoint("frontier") + ActivityFrame.ready("frontier"))
            } else {
                reply.json(401, ["error": ["code": "UNAUTHENTICATED"]])
            }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        for query in queries { _ = try await client.read(query) }
        let applied = Record<ResourceInvalidation>()
        let atReady = Record<[ResourceInvalidation]>()
        let statuses = Record<StreamStatus>()
        let watch = Task {
            try await client.watch { _, changes, _ in
                if !changes.isEmpty {
                    for query in queries { _ = try await client.read(query) }
                    for change in changes { _ = applied.add(change) }
                }
            } status: { phase in
                _ = statuses.add(phase)
                if phase == .current { _ = atReady.add(applied.values) }
            }
        }
        defer { watch.cancel() }

        try await waitFor { !atReady.values.isEmpty || statuses.values.contains(.stale) }
        let changes = try XCTUnwrap(atReady.values.first)
        XCTAssertEqual(changes.map(\.id), ["backup", "project"])
        XCTAssertEqual(changes.map(\.projectID), [nil, "p"])
        XCTAssertTrue(changes.allSatisfy { $0.entityID == nil && $0.entityKind == nil && $0.revision == nil })
        XCTAssertEqual(changes.map(\.occurredAt), ["2026-12-02T17:00:00.000001+00:00", nil])
        XCTAssertEqual(conditionalReads.values, [false, false, false, false, false, true])
        XCTAssertEqual(statuses.values, [.resynchronizing, .current])
        XCTAssertEqual(opened.values.count, 1)
        await client.close()
    }

    func testFastReplayReconcilesAllChangesBeforeReady() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let cursors = Record<String>()
        let ids = (1...300).map { "change-\($0)" }
        let pages = ids.map { ActivityFrame.change($0, cursor: "cursor-\($0)", project: "p") }.joined()
            + ActivityFrame.ready("cursor-change-300")
        service.install(on: server) { request, reply in
            guard request.path == "/v1/events" else { return false }
            let attempt = cursors.add(request.headers["last-event-id"] ?? request.query ?? "")
            if attempt == 1 {
                reply.stream()
                // Send both replay pages and ready in the same write.
                reply.write(pages)
            } else {
                reply.json(401, ["error": ["code": "UNAUTHENTICATED"]])
            }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let batches = Record<[String]>()
        let atReady = Record<[String]>()
        let statuses = Record<StreamStatus>()
        let watch = Task {
            try await client.watch(silenceLimit: .seconds(1)) { _, changes, _ in
                guard !changes.isEmpty else { return }
                if batches.add(changes.map(\.id)) == 1 {
                    try await Task.sleep(for: .milliseconds(1_300))
                }
            } status: { phase in
                _ = statuses.add(phase)
                if phase == .current { _ = atReady.add(batches.values.flatMap { $0 }) }
            }
        }
        defer { watch.cancel() }

        try await waitFor { !atReady.values.isEmpty || statuses.values.contains(.stale) }
        XCTAssertEqual(batches.values.first?.count, 256)
        XCTAssertEqual(try XCTUnwrap(atReady.values.first), ids)
        XCTAssertTrue(batches.values.allSatisfy { $0.count <= 256 })
        XCTAssertEqual(statuses.values, [.resynchronizing, .current])
        let live = await client.live
        XCTAssertTrue(live)
        XCTAssertEqual(cursors.values, ["cursor=boot"])
        try await waitFor { statuses.values.contains(.stale) }
        await client.close()
    }

    func testHTTP409CursorResetBootstrapsBeforeReopening() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let bootstraps = Record<Bool>()
        let cursors = Record<String>()
        service.install(on: server) { request, reply in
            if request.path == "/v1/workspace/bootstrap" {
                let attempt = bootstraps.add(true)
                reply.json(["data": ["projects": []], "event_cursor": "seed-\(attempt)"],
                           headers: ["Cache-Control": "no-store"])
                return true
            }
            guard request.path == "/v1/events" else { return false }
            if cursors.add(request.query ?? "") == 1 {
                ActivityFrame.refuseCursor(reply)
            } else {
                reply.stream()
                reply.write(ActivityFrame.ready("quiet-frontier"))
            }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let statuses = Record<StreamStatus>()
        let watch = Task { try await client.watch(apply: { _, _, _ in }, status: { _ = statuses.add($0) }) }
        defer { watch.cancel() }

        try await waitFor { statuses.values.contains(.current) }
        XCTAssertEqual(cursors.values, ["cursor=seed-1", "cursor=seed-2"])
        XCTAssertEqual(statuses.values, [.resynchronizing, .resynchronizing, .current])
        await client.close()
    }

    func testReconnectStaysFencedThroughDelayedResetAndQuietFrontier() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let streams = Record<LoopbackHTTPS.Reply>()
        let opened = Record<String>()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/events" else { return false }
            let attempt = opened.add(request.headers["last-event-id"] ?? request.query ?? "")
            reply.stream()
            if attempt == 2 { reply.write(ActivityFrame.checkpoint("replay-page")) }
            _ = streams.add(reply)
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let statuses = Record<StreamStatus>()
        let watch = Task { try await client.watch(apply: { _, _, _ in }, status: { _ = statuses.add($0) }) }
        defer { watch.cancel() }

        try await waitFor { streams.values.count == 1 }
        streams.values[0].write(ActivityFrame.ready("initial-frontier") + ActivityFrame.heartbeat)
        try await waitFor { statuses.values.contains(.current) }
        streams.values[0].end()

        try await waitFor { streams.values.count == 2 }
        try await Task.sleep(for: .milliseconds(350))
        XCTAssertEqual(statuses.values.last, .stale)
        await assertError(.stale) { try await client.sendOwnerCommand(intent("during-backlog"), verifyTarget: {}) }
        streams.values[1].write(ActivityFrame.reset)
        streams.values[1].end()

        try await waitFor { streams.values.count == 3 }
        try await Task.sleep(for: .milliseconds(350))
        XCTAssertEqual(statuses.values.last, .resynchronizing)
        XCTAssertEqual(statuses.values.filter { $0 == .current }.count, 1)
        streams.values[2].write(ActivityFrame.ready("quiet-frontier"))
        try await waitFor { statuses.values.filter { $0 == .current }.count >= 2 }
        XCTAssertEqual(statuses.values.filter { $0 == .current }.count, 2)
        XCTAssertEqual(opened.values, ["cursor=boot", "initial-frontier", "cursor=boot"])
        await client.close()
    }

    func testFailedBatchDiscardsAlreadyQueuedSuccessor() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let streams = Record<LoopbackHTTPS.Reply>()
        let opened = Record<String>()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/events" else { return false }
            if opened.add(request.headers["last-event-id"] ?? request.query ?? "") == 1 {
                reply.stream()
                reply.write(ActivityFrame.ready("before-failure"))
                _ = streams.add(reply)
            } else {
                reply.json(401, ["error": ["code": "UNAUTHENTICATED"]])
            }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let reconciled = Record<String>()
        let statuses = Record<StreamStatus>()
        let watch = Task {
            try await client.watch { _, changes, _ in
                for change in changes { _ = reconciled.add(change.id) }
                if changes.contains(where: { $0.id == "first" }) {
                    try await self.waitFor { statuses.values.contains(.stale) }
                    throw ClientError.offline
                }
            } status: { phase in
                _ = statuses.add(phase)
                // Keep stream shutdown suspended after EOF while a queued flush could run.
                if phase == .stale { try? await Task.sleep(for: .milliseconds(500)) }
            }
        }
        defer { watch.cancel() }
        try await waitFor { !streams.values.isEmpty && statuses.values.contains(.current) }
        streams.values[0].write(ActivityFrame.change("first", cursor: "failure", project: "p"))
        try await waitFor { reconciled.values == ["first"] }
        streams.values[0].write(ActivityFrame.change("second", cursor: "must-not-skip-failure", project: "p"))
        streams.values[0].end()

        await assertError(.pairingRequired) { try await watch.value }
        XCTAssertEqual(reconciled.values, ["first"])
        XCTAssertEqual(opened.values, ["cursor=boot", "before-failure"])
        await client.close()
    }

    func testStaleReplayAndResetStreamAdvancesOnlyAppliedCursor() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let opened = Record<String>()
        let bootstraps = Record<Bool>()
        service.install(on: server) { request, reply in
            if request.path == "/v1/workspace/bootstrap" {
                let attempt = bootstraps.add(true)
                reply.json(["data": ["projects": []], "event_cursor": "seed-\(attempt)"],
                           headers: ["Cache-Control": "no-store"])
                return true
            }
            guard request.path == "/v1/events" else { return false }
            switch opened.add(request.headers["last-event-id"] ?? request.query ?? "") {
            case 1:
                reply.stream()
                reply.write(ActivityFrame.change("repeat", cursor: "first-frontier", project: "p"))
                reply.write(ActivityFrame.ready("first-frontier"))
                DispatchQueue.global().asyncAfter(deadline: .now() + 0.55) { reply.end() }
            case 2:
                reply.stream()
                reply.write(ActivityFrame.change("repeat", cursor: "applied-2", project: "p"))
                reply.write(ActivityFrame.change("replayed", cursor: "replay-frontier", project: "p"))
                reply.write(ActivityFrame.ready("replay-frontier"))
                DispatchQueue.global().asyncAfter(deadline: .now() + 0.8) {
                    reply.write(ActivityFrame.reset)
                    reply.end()
                }
            default:
                reply.json(403, ["error": ["code": "FORBIDDEN"]])
            }
            return true
        }
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let reconciled = Record<String>()
        let statuses = Record<StreamStatus>()
        let currentCoverage = Record<[String]>()
        await assertError(.revoked) {
            try await client.watch { _, changes, _ in
                if changes.contains(where: { $0.id == "replayed" }) {
                    try await Task.sleep(for: .milliseconds(250))
                }
                for change in changes { _ = reconciled.add(change.id) }
            } status: { phase in
                _ = statuses.add(phase)
                if phase == .current { _ = currentCoverage.add(reconciled.values) }
            }
        }
        XCTAssertEqual(opened.values, ["cursor=seed-1", "first-frontier", "cursor=seed-2"])
        XCTAssertEqual(bootstraps.values.count, 2)
        XCTAssertEqual(reconciled.values, ["repeat", "replayed"])
        XCTAssertEqual(currentCoverage.values, [["repeat"], ["repeat", "replayed"]])
        XCTAssertTrue(statuses.values.contains(.stale))
        XCTAssertEqual(statuses.values.last, .revoked)
        await client.close()
    }

    private func live(_ client: ChecklistClient) async throws -> Task<Void, Error> {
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

    private func waitFor(_ condition: () -> Bool, line: UInt = #line) async throws {
        let deadline = ContinuousClock.now + .seconds(6)
        while !condition() {
            guard ContinuousClock.now < deadline else {
                XCTFail("Timed out waiting for the stream", line: line)
                throw ClientError.offline
            }
            try await Task.sleep(for: .milliseconds(20))
        }
    }

    private func pair(_ client: ChecklistClient, device: SoftwareDevice, service: ScriptedService) async throws {
        let probe = try await client.probe()
        XCTAssertFalse(probe.bound)
        XCTAssertEqual(probe.service.serverID, service.serverID)
        let fingerprint = try await client.pairingFingerprint()
        XCTAssertEqual(fingerprint, device.fingerprint)
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
    }

    private func assertError<T>(_ expected: ClientError, _ work: () async throws -> T) async {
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

    private func intent(_ form: String, revision: Int = 1) -> OwnerIntent {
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

    private func makeScratch(_ prefix: String) throws -> URL {
        let package = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent()
        let folder = package.appendingPathComponent(".build/\(prefix)-\(UUID())")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        return folder
    }

    private func retireScratch(_ folder: URL) {
        let trash = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".Trash", isDirectory: true)
        do { try FileManager.default.moveItem(at: folder, to: trash.appendingPathComponent(folder.lastPathComponent)) }
        catch { XCTFail("Disposable test input could not be moved to Trash") }
    }
}
