@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistTransport

/// CL-856 transport proofs: authoritative 404/410 checks, non-media isolation, and in-flight protection.
extension TransportTests {
    func testReadOrAbsentAcceptsOnlyChecklistServerNotFound() async throws {
        let mode = Record<String>()
        let (server, device, service, client) = try makeFixture { request, reply in
            guard request.path == "/v1/queries/media_round_header" else { return false }
            switch mode.values.last ?? "own" {
            case "own": reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
            case "no-header": reply.json(404, ["error": ["code": "NOT_FOUND"]])
            case "html": reply.send(404, bytes: Data("<html>404</html>".utf8), headers: ["Content-Type": "text/html", "Cache-Control": "no-store"])
            case "duplicate-key": reply.send(404, bytes: Data("{\"error\":{\"code\":\"NOT_FOUND\",\"code\":\"NOT_FOUND\"}}".utf8),
                                             headers: ["Content-Type": "application/json", "Cache-Control": "no-store"])
            case "wrong-code": reply.json(404, ["error": ["code": "ROUTE_NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
            default: reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]], headers: ["Cache-Control": "no-store"])
            }
            return true
        }
        defer { server.close() }
        try await pair(client, device: device, service: service)
        let query = ProjectionQuery(["v1", "queries", "media_round_header"],
                                    arguments: [.init(name: "project_id", value: "p"), .init(name: "round_id", value: "r")],
                                    projectID: "p", reusable: false)
        mode.add("own")
        let absent = try await client.readOrAbsent(query)
        XCTAssertNil(absent)

        for foreign in ["no-header", "html", "duplicate-key", "wrong-code", "503"] {
            mode.add(foreign)
            do {
                _ = try await client.readOrAbsent(query)
                XCTFail("Mode \(foreign) must not be treated as authoritative round absence")
            } catch ClientError.refused {}
        }
        await client.close()
    }

    func testExpired410RetiresOnlyAuthoritativeMediaDecision() async throws {
        try await withCommandClient { receiptReply, client, device in
            for method in ["media_decide", "media_adopt_suggestion"] {
                try await assertExpired410(method: method, receiptReply: receiptReply, client: client, device: device)
            }
            let otherScope = DraftScope(projectID: "p", form: "project:edit")
            let (otherID, _) = try await sendPending("project_edit", scope: otherScope, client: client, device: device)
            receiptReply.add("own-410")
            await assertRefused(410) { _ = try await client.recoverCommand(otherID) }
            let otherLeft = try await client.featureCommand(for: otherScope)
            XCTAssertEqual(otherLeft?.id, otherID)
        }
    }

    private func assertExpired410(
        method: String, receiptReply: Record<String>, client: ChecklistClient, device: SoftwareDevice
    ) async throws {
        let scope = DraftScope(projectID: "p", form: "media:decision:\(method)")
        let (id, _) = try await sendPending(method, scope: scope, client: client, device: device)
        for foreign in ["foreign-410", "wrong-410", "duplicate-410", "html-410"] {
            receiptReply.add(foreign)
            await assertRefused(410) { _ = try await client.recoverCommand(id) }
            let afterForeign = await client.retiredExpiredCommand(id)
            let stillThere = try await client.featureCommand(for: scope)
            XCTAssertFalse(afterForeign, "\(method) marked expired on \(foreign)")
            XCTAssertEqual(stillThere?.id, id, "\(method) retired on \(foreign)")
        }
        receiptReply.add("own-410")
        await assertRefused(410) { _ = try await client.recoverCommand(id) }
        let markedExpired = await client.retiredExpiredCommand(id)
        let afterOwn410 = try await client.featureCommand(for: scope)
        XCTAssertTrue(markedExpired)
        XCTAssertNil(afterOwn410)
    }

    func testInFlightMediaDecisionNeverRetiresOnConcurrent404Or410() async throws {
        try await withCommandClient { receiptReply, client, device in
            let scope = DraftScope(projectID: "p", form: "media:decision:inflight")
            let (id, intent) = try await sendPending("media_decide", scope: scope, client: client, device: device)
            receiptReply.add("own-404")
            let gate = FlightGate()
            device.permit(2)
            let retryTask = Task { try await client.retryOwnerCommand(id, matching: intent) { await gate.wait() } }
            await gate.waitUntilEntered()
            receiptReply.add("own-404")
            await assertError(.stale) { _ = try await client.recoverCommand(id, retiringSuperseded: scope) }
            receiptReply.add("own-410")
            await assertRefused(410) { _ = try await client.recoverCommand(id) }
            let duringFlight = try await client.featureCommand(for: scope)
            let expiredDuringFlight = await client.retiredExpiredCommand(id)
            XCTAssertFalse(expiredDuringFlight)
            XCTAssertEqual(duringFlight?.id, id, "In-flight command must never be retired by concurrent 404 or 410")
            await gate.release()
            _ = try? await retryTask.value

            receiptReply.add("own-410")
            await assertRefused(410) { _ = try await client.recoverCommand(id) }
            let afterFlight = try await client.featureCommand(for: scope)
            let expiredAfterFlight = await client.retiredExpiredCommand(id)
            XCTAssertTrue(expiredAfterFlight)
            XCTAssertNil(afterFlight)
        }
    }

    private func withCommandClient(
        _ body: (Record<String>, ChecklistClient, SoftwareDevice) async throws -> Void
    ) async throws {
        let receiptReply = Record<String>()
        let (server, device, service, client) = try makeFixture { request, reply in
            Self.routeCommand(request, reply: reply, receiptMode: receiptReply.values.last ?? "own-404")
        }
        defer { server.close() }
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        try await body(receiptReply, client, device)
        await client.close()
    }

    private static func routeCommand(
        _ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, receiptMode: String
    ) -> Bool {
        if request.path.hasPrefix("/v1/commands/") {
            switch request.method {
            case "GET": replyReceipt(receiptMode, to: reply)
            case "POST": reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]])
            default: return false
            }
            return true
        }
        guard request.path == "/v1/command-admissions", request.method == "POST" else { return false }
        let admission: [String: Any] = [
            "command_admission": ScriptedService.randomSecret(),
            "command_id": UUID().uuidString.lowercased(),
        ]
        reply.json(admission, headers: ["Cache-Control": "no-store"])
        return true
    }

    private static func replyReceipt(_ mode: String, to reply: LoopbackHTTPS.Reply) {
        switch mode {
        case "own-404": reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
        case "own-410": reply.json(410, ["error": ["code": "COMMAND_RESULT_EXPIRED"]], headers: ["Cache-Control": "no-store"])
        case "foreign-410": reply.json(410, ["error": ["code": "COMMAND_RESULT_EXPIRED"]])
        case "wrong-410": reply.json(410, ["error": ["code": "OTHER"]], headers: ["Cache-Control": "no-store"])
        case "duplicate-410": reply.send(410, bytes: Data("{\"error\":{\"code\":\"COMMAND_RESULT_EXPIRED\",\"code\":\"COMMAND_RESULT_EXPIRED\"}}".utf8),
                                             headers: ["Content-Type": "application/json", "Cache-Control": "no-store"])
        default: reply.send(410, bytes: Data("gone".utf8), headers: ["Content-Type": "text/plain", "Cache-Control": "no-store"])
        }
    }

    private func makeFixture(
        _ extra: @escaping ScriptedService.Extra
    ) throws -> (LoopbackHTTPS, SoftwareDevice, ScriptedService, ChecklistClient) {
        let server = try LoopbackHTTPS()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let client = server.client(storage: MemoryVault(), device: device)
        service.install(on: server, extra: extra)
        return (server, device, service, client)
    }

    private func sendPending(
        _ method: String, scope: DraftScope, client: ChecklistClient, device: SoftwareDevice
    ) async throws -> (String, OwnerIntent) {
        let intent = OwnerIntent(method: method, target: scope, arguments: Data("{\"project_id\":\"p\"}".utf8), bodyFields: .init(projectID: true))
        device.permit()
        do {
            _ = try await client.sendOwnerCommand(intent, feature: .init(scope: scope, content: Data("{}".utf8)), verifyTarget: {})
            XCTFail("Expected unknown outcome on 503")
            return ("", intent)
        } catch ClientError.outcomeUnknown(let id) { return (id, intent) }
    }

    private func assertRefused(_ status: Int, _ body: () async throws -> Void) async {
        do { try await body(); XCTFail("Expected HTTP \(status)") }
        catch ClientError.refused(let actual, _) { XCTAssertEqual(actual, status) }
        catch { XCTFail("Unexpected error: \(error)") }
    }
}

private actor FlightGate {
    private var entered = false, released = false
    private var enteredWaiter: CheckedContinuation<Void, Never>?
    private var releaseWaiter: CheckedContinuation<Void, Never>?

    func wait() async {
        entered = true
        enteredWaiter?.resume(); enteredWaiter = nil
        guard !released else { return }
        await withCheckedContinuation { releaseWaiter = $0 }
    }

    func waitUntilEntered() async {
        guard !entered else { return }
        await withCheckedContinuation { enteredWaiter = $0 }
    }

    func release() {
        released = true
        releaseWaiter?.resume(); releaseWaiter = nil
    }
}
