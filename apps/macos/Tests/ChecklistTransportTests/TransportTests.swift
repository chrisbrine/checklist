@testable import ChecklistTestFixtures
import CryptoKit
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
                                     route: selectedRoute, bodyFields: .init(pathArguments: ["task_id"]))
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

    func testFileStoreAndPresenceBoundSingleFlightRefreshAndLoss() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let root = try makeScratch("test-owner-refresh")
        defer { retireScratch(root) }
        let vault = PrivateFileStore(root: root, bundleID: "org.checklist.fixture")
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        service.install(on: server)
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let store = OwnerDeviceStore(files: vault)
        let pinned = try XCTUnwrap(store.pinned(client.origin))
        let binding = try XCTUnwrap(store.read(pinned)?.binding)
        let persisted = try XCTUnwrap(vault.read(pinned.account))
        XCTAssertTrue(binding.refresh?.isOwnerToken("refresh") == true)
        XCTAssertFalse(String(decoding: persisted, as: UTF8.self).contains("owner.access."))
        await client.close()

        let relaunched = server.client(storage: vault, device: device)
        let probe = try await relaunched.probe()
        XCTAssertTrue(probe.bound)
        await assertError(.signingUnavailable) { try await relaunched.refresh() }
        XCTAssertTrue(!server.requests.contains { $0.path == "/v1/auth/token/refresh" })
        device.permit()
        async let first: Void = relaunched.refresh()
        async let second: Void = relaunched.refresh()
        _ = try await (first, second)
        XCTAssertEqual(service.refreshCount, 1)
        let updated = try XCTUnwrap(store.read(pinned)?.binding)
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
}

extension TransportTests {
    func testPlainTextRequiresCompleteUncachedUTF8WithinServerLimit() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let path = "/v1/agents/session/received"
        let text = "\u{feff}**literal** café\n"
        service.install(on: server) { request, reply in
            guard request.path == path else { return false }
            Self.sendPlainTextReply(reply, query: request.query, defaultText: text)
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
        let large = try await client.readPlainText(query("oversize"))
        XCTAssertEqual(large.utf8.count, 8 * 1024 * 1024 + 1)
        let requests = server.requests.filter { $0.path == path }
        XCTAssertEqual(requests.filter {
            $0.headers["accept"] == "text/plain" && $0.headers["if-none-match"] == nil &&
                $0.headers["authorization"]?.hasPrefix("Bearer ") == true
        }.count, 9)
        await client.close()
    }

    private static func sendPlainTextReply(_ reply: LoopbackHTTPS.Reply, query: String?, defaultText: String) {
        var headers = ["Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store",
                       "ETag": "\"1-\(String(repeating: "a", count: 64))\""]
        if query == "mode=oversize" {
            reply.send(200, bytes: Data(repeating: 0x61, count: 8 * 1024 * 1024 + 1), headers: headers)
            return
        }
        let headerOverrides: [String: (String, String)] = [
            "mode=cache": ("Cache-Control", "private, no-cache"),
            "mode=no-charset": ("Content-Type", "text/plain"),
            "mode=wrong-charset": ("Content-Type", "text/plain; charset=iso-8859-1"),
            "mode=wrong-mime": ("Content-Type", "text/html; charset=utf-8"),
        ]
        if let query, let (key, value) = headerOverrides[query] { headers[key] = value }
        let status = query == "mode=partial" ? 206 : 200
        let bytes = query == "mode=invalid-utf8" ? Data([0xc3, 0x28]) : Data(defaultText.utf8)
        reply.send(status, bytes: bytes, headers: headers)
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

    func makeTransportHarness() throws -> (
        server: LoopbackHTTPS, vault: MemoryVault, device: SoftwareDevice, service: ScriptedService
    ) {
        let server = try LoopbackHTTPS()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        return (server, MemoryVault(), device, service)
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

    func unknown(_ work: () async throws -> CommandReceipt) async throws -> String {
        do { _ = try await work() }
        catch ClientError.outcomeUnknown(let id) { return id }
        XCTFail("Expected an unknown command outcome")
        throw ClientError.invalidResponse
    }

    nonisolated static func receipt(_ id: String) -> [String: Any] {
        ["command_id": id, "command_outcome": "committed", "data": ["answered": true]]
    }

    func intent(_ form: String, revision: Int = 1) -> OwnerIntent {
        OwnerIntent(method: "human_request_answer", target: .init(projectID: "p", form: form),
                    arguments: Data("{\"answer\":\"synthetic\",\"expected_revision\":\(revision)}".utf8))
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
        let manager = FileManager.default
        let trash = manager.homeDirectoryForCurrentUser.appending(path: ".Trash/\(folder.lastPathComponent)")
        do {
            try manager.moveItem(at: folder, to: trash)
            XCTAssertFalse(manager.fileExists(atPath: folder.path))
            XCTAssertTrue(manager.fileExists(atPath: trash.path))
        } catch { XCTFail("Disposable test input could not be moved to Trash") }
    }
}
