@testable import ChecklistTestFixtures
import CryptoKit
import Security
import XCTest
@testable import ChecklistTransport

extension TransportTests {
    private static func replySeedBootstrap(_ reply: LoopbackHTTPS.Reply, bootstraps: Record<Bool>) {
        let attempt = bootstraps.add(true)
        reply.json(["data": ["projects": []], "event_cursor": "seed-\(attempt)"],
                   headers: ["Cache-Control": "no-store"])
    }

    func testHTTP409CursorResetBootstrapsBeforeReopening() async throws {
        let (server, _, device, service) = try makeTransportHarness()
        defer { server.close() }
        let bootstraps = Record<Bool>()
        let cursors = Record<String>()
        service.install(on: server) { request, reply in
            if request.path == "/v1/workspace/bootstrap" {
                Self.replySeedBootstrap(reply, bootstraps: bootstraps)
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
        let (client, statuses, watch) = try await openQuietWatch(server: server, device: device, service: service)
        defer { watch.cancel() }

        try await waitFor { statuses.values.contains(.current) }
        XCTAssertEqual(cursors.values, ["cursor=seed-1", "cursor=seed-2"])
        XCTAssertEqual(statuses.values, [.resynchronizing, .resynchronizing, .current])
        await client.close()
    }

    private func openQuietWatch(
        server: LoopbackHTTPS, device: SoftwareDevice, service: ScriptedService
    ) async throws -> (ChecklistClient, Record<StreamStatus>, Task<Void, Error>) {
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let statuses = Record<StreamStatus>()
        let watch = Task { try await client.watch(apply: { _, _, _ in }, status: { _ = statuses.add($0) }) }
        return (client, statuses, watch)
    }

    private func makeEventHarness(
        _ handler: @escaping @Sendable (Int, LoopbackHTTPS.Reply, Record<LoopbackHTTPS.Reply>) -> Void
    ) throws -> (server: LoopbackHTTPS, device: SoftwareDevice, service: ScriptedService,
                 streams: Record<LoopbackHTTPS.Reply>, opened: Record<String>) {
        let (server, _, device, service) = try makeTransportHarness()
        let streams = Record<LoopbackHTTPS.Reply>()
        let opened = Record<String>()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/events" else { return false }
            let attempt = opened.add(request.headers["last-event-id"] ?? request.query ?? "")
            handler(attempt, reply, streams)
            return true
        }
        return (server, device, service, streams, opened)
    }

    func testReconnectStaysFencedThroughDelayedResetAndQuietFrontier() async throws {
        let (server, device, service, streams, opened) = try makeEventHarness { attempt, reply, streams in
            reply.stream()
            if attempt == 2 { reply.write(ActivityFrame.checkpoint("replay-page")) }
            _ = streams.add(reply)
        }
        defer { server.close() }
        let (client, statuses, watch) = try await openQuietWatch(server: server, device: device, service: service)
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
        let (server, device, service, streams, opened) = try makeEventHarness { attempt, reply, streams in
            if attempt == 1 {
                reply.stream()
                reply.write(ActivityFrame.ready("before-failure"))
                _ = streams.add(reply)
            } else {
                reply.json(401, ["error": ["code": "UNAUTHENTICATED"]])
            }
        }
        defer { server.close() }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let reconciled = Record<String>()
        let statuses = Record<StreamStatus>()
        let watch = Task {
            try await client.watch { _, changes, _ in
                for change in changes { _ = reconciled.add(change.id) }
                let hasFirst = changes.contains { $0.id == "first" }
                guard hasFirst else { return }
                try await self.waitFor { statuses.values.contains(.stale) }
                throw ClientError.offline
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
        let (server, vault, device, service) = try makeTransportHarness()
        defer { server.close() }
        let opened = Record<String>()
        let bootstraps = Record<Bool>()
        installStaleResetFixture(service: service, on: server, opened: opened, bootstraps: bootstraps)
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let reconciled = Record<String>()
        let statuses = Record<StreamStatus>()
        let currentCoverage = Record<[String]>()
        await assertError(.revoked) {
            try await client.watch { _, changes, _ in
                let hasReplayed = changes.contains { $0.id == "replayed" }
                if hasReplayed { try await Task.sleep(for: .milliseconds(250)) }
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

    private func installStaleResetFixture(
        service: ScriptedService, on server: LoopbackHTTPS, opened: Record<String>, bootstraps: Record<Bool>
    ) {
        service.install(on: server) { request, reply in
            if request.path == "/v1/workspace/bootstrap" {
                Self.replySeedBootstrap(reply, bootstraps: bootstraps)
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
    }
}
