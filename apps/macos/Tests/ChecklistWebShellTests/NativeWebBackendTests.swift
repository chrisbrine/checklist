import Foundation
import XCTest
@testable import ChecklistTransport
@testable import ChecklistWebBridge

final class NativeWebBackendTests: XCTestCase {
    private let command = "10000000-0000-4000-8000-000000000001"

    /// Each page method's arguments and the server's SHA-256 over canonical `{"args","method","project_id"}`
    /// without `project_id` in `args`, computed independently of the transport's canonical JSON.
    private let signed: [(method: String, args: [String: Any], digest: String)] = [
        ("message_send", ["task_id": "t", "body": "hello"],
         "fdf5c436ec7dd7d6bcab14c9b3ee373f4aaaabad657f4060b1d52df8d4a53fe0"),
        ("human_request_answer", ["request_id": "r", "expected_revision": 3, "form_revision": 1,
                                  "answers": [["field_id": "f", "text": "yes"]]],
         "f33f8f3a8ae8e6b7b5d156df184e837b5b80bc658df8c4ef6d64c8ef52c79816"),
        ("human_request_snooze", ["request_id": "r", "expected_revision": 3, "form_revision": 1, "snoozed": true],
         "2dbd1682469019bd40455032a94904837197428db5f25cd34e83fec130d61be1"),
        ("human_request_cancel", ["request_id": "r", "expected_revision": 3],
         "c49f3c8f58208b02fc2d970c5c07998affecf89c892f1adda9f8fc1e3da3aa7e"),
    ]

    private func write(_ method: String, _ args: [String: Any]) throws -> BridgeWrite {
        try XCTUnwrap(try BridgeRequest(message: [
            "id": "m1", "kind": "write", "method": method, "project_id": "proj", "args": args, "command_id": command,
        ] as [String: Any]).write)
    }

    /// The transport's owner command digest: `{"method","project_id","args":normalized}` in canonical JSON.
    private func commandDigest(_ intent: OwnerIntent, normalized: Data) throws -> String {
        let args = try JSONSerialization.jsonObject(with: normalized)
        let logical = try JSONSerialization.data(withJSONObject: [
            "method": intent.method, "project_id": try XCTUnwrap(intent.target.projectID), "args": args,
        ] as [String: Any])
        return try CanonicalJSON.encode(logical).sha256
    }

    func testEveryPageCommandSignsWithoutProjectAndSendsItInTheBody() throws {
        for (method, args, digest) in signed {
            let request = try write(method, args)
            let intent = try NativeWebBackend.intent(request)
            XCTAssertEqual(intent.method, method)
            XCTAssertEqual(intent.target, DraftScope(projectID: "proj", form: "web:\(command)"))
            let parts = try intent.parts()
            let wire = try XCTUnwrap(JSONSerialization.jsonObject(with: parts.wire) as? [String: Any])
            XCTAssertEqual(wire["project_id"] as? String, "proj", "\(method) sends project_id in the HTTP body")
            XCTAssertNil(wire["command_id"])
            let normalized = try XCTUnwrap(JSONSerialization.jsonObject(with: parts.normalized) as? [String: Any])
            XCTAssertNil(normalized["project_id"], "\(method) signs arguments without project_id")
            XCTAssertEqual(try CanonicalJSON.encode(parts.normalized), try CanonicalJSON.encode(request.arguments))
            XCTAssertEqual(try commandDigest(intent, normalized: parts.normalized), digest, method)
            XCTAssertTrue(try intent.matches(try NativeWebBackend.intent(request)), "a page retry builds the identical intent")
        }
    }

    func testRecoveredReceiptsTranslateLikeSentOnes() throws {
        let request = try write("message_send", ["task_id": "t", "body": "hello"])
        let reply = try NativeWebBackend.translate(outcome: "succeeded", nativeID: "n1", body: ["data": ["id": "m"]], request)
        let envelope = try XCTUnwrap(JSONSerialization.jsonObject(with: Data((reply.body ?? "").utf8)) as? [String: Any])
        XCTAssertEqual(envelope["command_id"] as? String, command)
        XCTAssertEqual(envelope["result"] as? [String: String], ["id": "m", "project_id": "proj"])
        XCTAssertThrowsError(try NativeWebBackend.translate(
            outcome: "rejected", nativeID: "n1",
            body: ["error": ["code": "REVISION_CONFLICT", "details": [:] as [String: Any]]], request
        )) {
            let failure = $0 as? BridgeHTTPFailure
            XCTAssertEqual(failure?.reply, .refusal(409, code: "REVISION_CONFLICT"))
            XCTAssertEqual(failure?.nativeID, "n1")
            XCTAssertEqual(failure?.terminal, true)
        }
        XCTAssertThrowsError(try NativeWebBackend.translate(outcome: "rejected", nativeID: "n1", body: [:], request)) {
            let failure = $0 as? BridgeHTTPFailure
            XCTAssertEqual(failure?.reply, .refusal(409, code: "REQUEST_CHANGED"))
            XCTAssertEqual(failure?.nativeID, "n1")
            XCTAssertEqual(failure?.terminal, true)
        }
        for pending in ["accepted", "unknown"] {
            XCTAssertThrowsError(try NativeWebBackend.translate(outcome: pending, nativeID: "n1", body: [:], request)) {
                XCTAssertEqual(($0 as? BridgeUnavailable)?.nativeID, "n1", pending)
            }
        }
    }

    func testNativeErrorsMapToThePageRefusalVocabulary() {
        func status(_ error: ClientError) -> Int? { (NativeWebBackend.mapped(error) as? BridgeHTTPFailure)?.reply.status }
        XCTAssertEqual(status(.refused(status: 409, code: "REQUEST_CHANGED")), 409)
        XCTAssertEqual(status(.refused(status: 403, code: "CAPABILITY_FORBIDDEN")), 403)
        XCTAssertEqual(status(.pairingRequired), 401)
        XCTAssertEqual(status(.revoked), 401)
        XCTAssertEqual(status(.invalidRequest), 400)
        XCTAssertEqual(status(.responseTooLarge), 413)
        for ambiguous: ClientError in [.offline, .stale, .outcomeUnknown(command), .trust] {
            XCTAssertTrue(NativeWebBackend.mapped(ambiguous) is BridgeUnavailable, "\(ambiguous)")
        }
        XCTAssertEqual((NativeWebBackend.mapped(ClientError.offline, nativeID: "n1") as? BridgeUnavailable)?.nativeID, "n1")
        XCTAssertEqual((NativeWebBackend.mapped(ClientError.refused(status: 403, code: nil), nativeID: "n1") as? BridgeHTTPFailure)?
            .nativeID, "n1")
    }

    func testFreshPairedBootstrapRestoresAccessBeforeSucceeding() async throws {
        let json = #"{"server_id":"10000000-0000-4000-8000-000000000001","incarnation":"10000000-0000-4000-8000-000000000002","authority_epoch":"1","version":"1","capabilities":[]}"#
        let service = try JSONDecoder().decode(ServiceIdentity.self, from: Data(json.utf8))
        let bound = ConnectionProbe(service: service, bound: true, refreshAvailable: true)
        let restored = LockFlag()
        try await NativeWebBackend.establishAccess(
            probe: { bound },
            hasAccess: { if !restored.value { throw ClientError.pairingRequired } },
            restore: { restored.set() }
        )
        XCTAssertTrue(restored.value, "fresh paired shell must restore access before bootstrap succeeds")

        let skipped = LockFlag()
        try await NativeWebBackend.establishAccess(
            probe: { bound }, hasAccess: {}, restore: { skipped.set() }
        )
        XCTAssertFalse(skipped.value, "already-live session does not renew redundantly")

        do {
            try await NativeWebBackend.establishAccess(
                probe: { ConnectionProbe(service: service, bound: false, refreshAvailable: false) },
                hasAccess: {}, restore: {}
            )
            XCTFail("unbound installation must fail bootstrap with 401")
        } catch let failure as BridgeHTTPFailure {
            XCTAssertEqual(failure.reply.status, 401)
        }
    }

    func testRecoveryAndReadReturn401WhenLocalAccessTokenIsAbsentOrExpired() async throws {
        let client = ChecklistClient(origin: try ServerOrigin("https://checklist.example"))
        let scope = InstallationScope(
            origin: client.origin, serverID: "10000000-0000-4000-8000-000000000001",
            incarnation: "10000000-0000-4000-8000-000000000002",
            authorityEpoch: "1", issuer: "iss", issuerGeneration: "1"
        )
        await client.seedBoundWithoutAccessForTest(scope: scope)
        do {
            _ = try await client.read(ProjectionQuery(["v1", "commands", "n1"], reusable: false))
            XCTFail("native read without access token yields stale")
        } catch ClientError.stale {}

        let nativeID = "40000000-0000-4000-8000-000000000004"
        let request = try write("message_send", ["task_id": "t", "body": "hello"])
        do {
            _ = try await NativeWebBackend.recover(nativeID, request, through: client)
            XCTFail("recover without access token must report 401")
        } catch let failure as BridgeHTTPFailure {
            XCTAssertEqual(failure.reply.status, 401)
            XCTAssertEqual(failure.nativeID, nativeID)
        }

        let backend = NativeWebBackend(client: client)
        do {
            _ = try await backend.read(path: "/v1/projects")
            XCTFail("read without access token must report 401")
        } catch let failure as BridgeHTTPFailure {
            XCTAssertEqual(failure.reply.status, 401)
        }

        await client.seedExpiredAccessForTest(scope: scope)
        do {
            _ = try await NativeWebBackend.recover(nativeID, request, through: client)
            XCTFail("recover with expired access token must report 401")
        } catch let failure as BridgeHTTPFailure {
            XCTAssertEqual(failure.reply.status, 401)
            XCTAssertEqual(failure.nativeID, nativeID)
        }
    }

    private func stubClient() async throws -> (ChecklistClient, InstallationScope) {
        let origin = try ServerOrigin("https://checklist.example")
        let scope = InstallationScope(
            origin: origin, serverID: "10000000-0000-4000-8000-000000000001",
            incarnation: "10000000-0000-4000-8000-000000000002",
            authorityEpoch: "1", issuer: "iss", issuerGeneration: "1"
        )
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [ReceiptStubProtocol.self]
        let storage = MemoryStorage()
        let client = ChecklistClient(
            http: HTTPS(origin: origin, configuration: config, testRoots: []),
            storage: storage, device: EnclaveDevice(storage: .init(files: storage))
        )
        await client.seedLiveAccessForTest(scope: scope)
        return (client, scope)
    }

    private func rejectingBackend(
        client: ChecklistClient, nativeID: String, status: Int, body: String, submits: LockCounter
    ) -> NativeWebBackend {
        NativeWebBackend(
            client: client,
            submit: { cmd, _ in
                submits.increment()
                let reply = HTTPReply(
                    response: HTTPURLResponse(url: URL(string: "https://checklist.example/v1/commands/\(nativeID)")!,
                                              statusCode: status, httpVersion: nil, headerFields: ["Content-Type": "application/json"])!,
                    body: Data(body.utf8)
                )
                let receipt = try CommandReceipt(reply: reply, id: nativeID, enrollment: false)
                return BridgeCommit(nativeID: receipt.id, reply: try NativeWebBackend.translate(receipt, cmd))
            },
            recover: { try await NativeWebBackend.recover($0, $1, through: client) }
        )
    }

    func testRealHTTPRecoveryPreservesNon2xxRejectionReceiptAndErrorCode() async throws {
        let nativeID = "50000000-0000-4000-8000-000000000005"
        let (client, _) = try await stubClient()
        let rejectionBody = #"{"command_id":"\#(nativeID)","command_outcome":"rejected","error":{"code":"REVISION_CONFLICT","details":{}}}"#
        let request = try write("human_request_answer", ["request_id": "r", "expected_revision": 3, "form_revision": 1, "answers": []])
        let submitCount = LockCounter()
        let backend = rejectingBackend(client: client, nativeID: nativeID, status: 412, body: rejectionBody, submits: submitCount)

        do { _ = try await backend.write(request); XCTFail("expected first rejection") } catch let failure as BridgeHTTPFailure {
            XCTAssertEqual(failure.reply, .refusal(409, code: "REVISION_CONFLICT"))
        }
        ReceiptStubProtocol.set(status: 412, body: rejectionBody)
        do { _ = try await backend.write(request); XCTFail("expected recovered HTTP 412 rejection") } catch let failure as BridgeHTTPFailure {
            XCTAssertEqual(failure.reply, .refusal(409, code: "REVISION_CONFLICT"))
            XCTAssertEqual(failure.nativeID, nativeID)
        }
        XCTAssertEqual(submitCount.value, 1, "same-UUID retry recovers via GET without resubmitting")
        XCTAssertEqual(ReceiptStubProtocol.lastPath(), "/v1/commands/\(nativeID)")
    }

    func testLedgerHTTPRecoveryHandlesPolicy403Bare403RevocationAnd200WithoutResubmitting() async throws {
        let nativeID = "50000000-0000-4000-8000-000000000006"
        let (client, scope) = try await stubClient()
        let request = try write("message_send", ["task_id": "t", "body": "hello"])
        let policyBody = #"{"command_id":"\#(nativeID)","command_outcome":"rejected","error":{"code":"POLICY_DENIED","details":{}}}"#
        let submitCount = LockCounter()
        let backend = rejectingBackend(client: client, nativeID: nativeID, status: 403, body: policyBody, submits: submitCount)

        do { _ = try await backend.write(request); XCTFail("expected initial 403 policy refusal") } catch let failure as BridgeHTTPFailure {
            XCTAssertEqual(failure.reply, .refusal(409, code: "POLICY_DENIED"))
        }
        ReceiptStubProtocol.set(status: 403, body: policyBody)
        do { _ = try await backend.write(request); XCTFail("expected ledger GET recovery 403 policy refusal") } catch let failure as BridgeHTTPFailure {
            XCTAssertEqual(failure.reply, .refusal(409, code: "POLICY_DENIED"))
        }
        _ = try await client.currentScope()

        ReceiptStubProtocol.set(status: 403, body: "{}")
        do { _ = try await backend.write(request); XCTFail("expected bare 403 auth loss") } catch let failure as BridgeHTTPFailure {
            XCTAssertEqual(failure.reply.status, 401)
            XCTAssertEqual(failure.nativeID, nativeID)
        }
        do { _ = try await client.currentScope(); XCTFail("bare 403 must fence the client") } catch ClientError.pairingRequired {}

        await client.seedLiveAccessForTest(scope: scope)
        ReceiptStubProtocol.set(status: 200, body: #"{"command_id":"\#(nativeID)","command_outcome":"succeeded","data":{"id":"m"}}"#)
        let ok = try await backend.write(request)
        XCTAssertEqual(ok.status, 200)
        XCTAssertTrue(ok.body?.contains(command) == true)
        XCTAssertEqual(submitCount.value, 1, "revocation preserved the completed binding and later recovery never resubmitted")
    }

    func testStale401RecoveryReplyDoesNotFenceReplacementCredentials() async throws {
        let nativeID = "50000000-0000-4000-8000-000000000007"
        let (client, scope) = try await stubClient()
        let request = try write("message_send", ["task_id": "t", "body": "hello"])
        ReceiptStubProtocol.set(status: 401, body: "{}") {
            let rotated = DispatchSemaphore(value: 0)
            Task { await client.rotateAuthorityForTest(scope: scope); rotated.signal() }
            rotated.wait()
        }
        do {
            _ = try await NativeWebBackend.recover(nativeID, request, through: client)
            XCTFail("stale reply after authority rotation must report unavailable, not 401")
        } catch let unavailable as BridgeUnavailable {
            XCTAssertEqual(unavailable.nativeID, nativeID)
        }
        _ = try await client.currentScope()
    }
}

private final class LockFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var flag = false
    var value: Bool { lock.withLock { flag } }
    func set() { lock.withLock { flag = true } }
}

private final class LockCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    var value: Int { lock.withLock { count } }
    func increment() { lock.withLock { count += 1 } }
}

private final class MemoryStorage: PrivateStorage, @unchecked Sendable {
    private let lock = NSLock()
    private var files: [String: Data] = [:]
    func read(_ account: String) throws -> Data? { lock.withLock { files[account] } }
    func update(_ account: String, _ replace: (Data?) throws -> Data?) throws {
        try lock.withLock { files[account] = try replace(files[account]) }
    }
}

private final class ReceiptStubProtocol: URLProtocol {
    private static let lock = NSLock()
    private nonisolated(unsafe) static var status = 200
    private nonisolated(unsafe) static var body = "{}"
    private nonisolated(unsafe) static var seenPath: String?
    private nonisolated(unsafe) static var onRequest: (@Sendable () -> Void)?

    static func set(status: Int, body: String, onRequest: (@Sendable () -> Void)? = nil) {
        lock.withLock { self.status = status; self.body = body; self.seenPath = nil; self.onRequest = onRequest }
    }

    static func lastPath() -> String? { lock.withLock { seenPath } }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        let (code, text, hook) = Self.lock.withLock {
            Self.seenPath = request.url?.path
            return (Self.status, Self.body, Self.onRequest)
        }
        hook?()
        let response = HTTPURLResponse(
            url: request.url!, statusCode: code, httpVersion: "HTTP/1.1",
            headerFields: ["Content-Type": "application/json", "Cache-Control": "no-store"]
        )!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

private extension ChecklistClient {
    func seedBoundWithoutAccessForTest(scope: InstallationScope) {
        binding = OwnerBinding(scope: scope, refresh: nil)
        access = nil
        accessExpiry = nil
    }

    func seedExpiredAccessForTest(scope: InstallationScope) {
        binding = OwnerBinding(scope: scope, refresh: nil)
        access = "owner.access.expired"
        accessExpiry = .now - .seconds(5)
    }

    func seedLiveAccessForTest(scope: InstallationScope) {
        binding = OwnerBinding(scope: scope, refresh: nil)
        access = "owner.access.live"
        accessExpiry = .now + .seconds(300)
    }

    func rotateAuthorityForTest(scope: InstallationScope) {
        authorityStamp = UUID()
        seedLiveAccessForTest(scope: scope)
    }
}
