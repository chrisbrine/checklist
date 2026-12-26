@testable import ChecklistTestFixtures
import XCTest
@testable import ChecklistTransport

extension TransportTests {
    func testOwnerWatchRevalidatesAfterQuietReplay() async throws {
        let fixture = try QuietReplayFixture()
        defer { fixture.server.close() }
        let client = fixture.server.client(storage: MemoryVault(), device: fixture.device)
        try await pair(client, device: fixture.device, service: fixture.service)
        let pages = Record<Int>()
        let phases = Record<StreamStatus>()
        let watch = Task {
            try await client.watchWithReconnect { _, _, generation in
                let page = try await client.read(QuietReplayFixture.query).decode(Int.self)
                try generation.publish { pages.add(page) }
            } status: { phases.add($0) }
        }
        defer { watch.cancel() }
        try await waitFor { phases.values.last == .current }
        XCTAssertEqual(pages.values, [1])

        fixture.stage.add(.offline)
        try XCTUnwrap(fixture.streams.values.last).drop()
        try await waitFor { phases.values.last == .stale }
        await assertError(.offline) { try await client.read(QuietReplayFixture.query) }

        fixture.stage.add(.restored)
        try await waitFor { phases.values.last == .current }
        XCTAssertEqual(fixture.cursors.values, ["cursor=boot", "frontier"])
        XCTAssertEqual(pages.values, [1, 2])
        let retried = try await client.read(QuietReplayFixture.query).decode(Int.self)
        XCTAssertEqual(retried, 2)
        XCTAssertEqual(fixture.service.refreshCount, 0)
    }

    func testOwnerWatchRetriesWhenRefreshChallengeIsUnavailable() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        installInterruptedOwnerStream(service, on: server)
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        device.permit()

        let phases = Record<StreamStatus>()
        let watch = Task {
            try await client.watchWithReconnect(apply: { _, _, _ in }, status: { phases.add($0) })
        }
        defer { watch.cancel() }
        try await waitFor { phases.values.last == .current }
        let events = "/v1/events"
        let challenge = "/v1/auth/token/challenge"
        let traced = server.requests.map(\.path).filter { $0 == events || $0 == challenge }
        XCTAssertEqual(traced, [events, challenge, challenge, events])
        XCTAssertEqual(service.refreshCount, 1)
        XCTAssertEqual(device.signaturesProduced, 2)
        XCTAssertEqual(server.requests.count { $0.path == "/v1/auth/owner/pair/finish" }, 1)
    }

    private func installInterruptedOwnerStream(_ service: ScriptedService, on server: LoopbackHTTPS) {
        let events = Record<Bool>()
        let challenges = Record<Bool>()
        service.install(on: server) { request, reply in
            switch request.path {
            case "/v1/events":
                guard events.add(true) == 1 else { return false }
                reply.json(401, ["error": ["code": "UNAUTHORIZED"]])
            case "/v1/auth/token/challenge":
                guard challenges.add(true) == 1 else { return false }
                reply.json(503, ["error": ["code": "TEMPORARILY_UNAVAILABLE"]])
            default: return false
            }
            return true
        }
    }
}

private struct QuietReplayFixture {
    enum Stage: Equatable, Sendable { case initial, offline, restored }

    static let query = ProjectionQuery(["v1", "tickets"])
    let server: LoopbackHTTPS
    let device = SoftwareDevice()
    let service: ScriptedService
    let stage = Record<Stage>()
    let streams = Record<LoopbackHTTPS.Reply>()
    let cursors = Record<String>()

    init() throws {
        server = try LoopbackHTTPS()
        service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        stage.add(.initial)
        service.install(on: server) { [stage, streams, cursors] request, reply in
            let current = stage.values.last
            if current == .offline {
                reply.drop()
                return true
            }
            switch request.path {
            case "/v1/events":
                streams.add(reply)
                cursors.add(request.headers["last-event-id"] ?? request.query ?? "")
                reply.stream()
                reply.write(ActivityFrame.ready("frontier"))
            case "/v1/tickets":
                reply.json(["data": current == .restored ? 2 : 1])
            default: return false
            }
            return true
        }
    }
}
