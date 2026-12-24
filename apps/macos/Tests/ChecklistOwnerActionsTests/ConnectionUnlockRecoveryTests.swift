import AppKit
import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport

@MainActor
final class ConnectionUnlockRecoveryTests: XCTestCase {
    func testConnectionModelSurvivesSigningUnavailableAndRecoversOnUnlockNotification() async throws {
        let harness = try ConnectionUnlockHarness()
        defer { harness.cleanup() }
        let (connection, watcher, wakeCenter) = try await harness.startConnected()
        defer { connection.watchTask?.cancel() }

        try await enterLockedWaiting(harness, connection)
        XCTAssertNotNil(connection.watchTask, "watchTask must stay alive while waiting for unlock")
        XCTAssertNil(connection.settingsClient, "Writes stay paused while waiting for unlock")
        XCTAssertEqual(connection.status, "Waiting for this Mac to unlock to reconnect.")
        XCTAssertEqual(watcher.status, .waitingForUnlock)
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertEqual(harness.challengeCount, 0)

        harness.device.permit()
        wakeCenter.post(name: .init("com.apple.screenIsUnlocked"), object: nil)
        try await waitUntil { connection.streamStatus == .current && watcher.status == .current }
        XCTAssertTrue(connection.client === harness.client, "Recovery must reuse existing ChecklistClient")
        XCTAssertTrue(connection.settingsClient === harness.client)
        XCTAssertEqual(connection.status, "Connected")
        XCTAssertEqual(harness.challengeCount, 1)
        XCTAssertEqual(harness.service.refreshCount, 1)
    }

    func testManualReconnectAndDefaultWakeNotificationsAndRevocationFailClosed() async throws {
        let names = Set(ConnectionWakeObserver.defaultNotifications.map(\.1))
        XCTAssertTrue(names.contains(.init("com.apple.screenIsUnlocked")))
        XCTAssertTrue(names.contains(NSWorkspace.screensDidWakeNotification))
        XCTAssertTrue(names.contains(NSWorkspace.didWakeNotification))
        XCTAssertTrue(names.contains(NSApplication.didBecomeActiveNotification))

        let harness = try ConnectionUnlockHarness()
        defer { harness.cleanup() }
        let (connection, _, wakeCenter) = try await harness.startConnected()
        defer { connection.watchTask?.cancel() }

        try await enterLockedWaiting(harness, connection)
        harness.device.permit()
        connection.reconnect()
        try await waitUntil { connection.streamStatus == .current }
        XCTAssertTrue(connection.client === harness.client)
        XCTAssertEqual(harness.service.refreshCount, 1)

        harness.revokeNextChallenge()
        try await enterLockedWaiting(harness, connection)
        harness.device.permit()
        wakeCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        try await waitUntil { connection.streamStatus == .revoked && connection.watchTask == nil }
        let requestsAtRevoke = harness.server.requests.count
        wakeCenter.post(name: NSApplication.didBecomeActiveNotification, object: nil)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(harness.server.requests.count, requestsAtRevoke, "Revoked client must not auto-retry on wake")
    }

    func testFailedReconnectIsTriedAgainOnWakeAndByItself() async throws {
        for (delay, wakes) in [(Duration.seconds(60), true), (.milliseconds(50), false)] {
            let harness = try ConnectionUnlockHarness()
            defer { harness.cleanup() }
            try await harness.pair()
            let (connection, watcher, wakeCenter) = harness.makeConnection(retryDelay: delay)
            defer { connection.watchTask?.cancel() }
            harness.server.cutHandshakes(true)
            await connection.connect()
            await connection.connect()
            XCTAssertNil(connection.watchTask)
            XCTAssertTrue(connection.retryOnWake, "A failed Reconnect must not turn the retry off")

            harness.server.cutHandshakes(false)
            harness.device.permit()
            if wakes { wakeCenter.post(name: NSWorkspace.didWakeNotification, object: nil) }
            try await waitUntil { connection.streamStatus == .current && watcher.status == .current }
        }
    }

    func testAnEditedServerAddressIsNotTriedWithoutTheOwner() async throws {
        let harness = try ConnectionUnlockHarness()
        defer { harness.cleanup() }
        let (connection, _, wakeCenter) = harness.makeConnection(retryDelay: .seconds(60))
        harness.server.cutHandshakes(true)
        await connection.connect()
        connection.originText += "0"
        XCTAssertFalse(connection.retryOnWake)
        wakeCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertTrue(connection.client === harness.client)
    }

    func testCertificateFailureIsCheckedAgainOnWakeAndStillRefused() async throws {
        let (server, other) = (try LoopbackHTTPS(), try LoopbackHTTPS())
        defer { server.close(); other.close() }
        let untrusted = server.client(roots: [other.certificate], storage: MemoryVault(), device: SoftwareDevice())
        let suite = "ConnectionUnlockRecoveryTests." + UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { preferences.removePersistentDomain(forName: suite) }
        preferences.set(untrusted.origin.description, forKey: "serverOrigin")
        let wakeCenter = NotificationCenter()
        let connection = ConnectionModel(windowSmoke: false, preferences: preferences, client: untrusted,
                                         wakeNotifications: [(wakeCenter, NSWorkspace.didWakeNotification)])
        let refused = "The certificate or server name could not be verified by macOS."
        await connection.resume()
        XCTAssertEqual(connection.status, refused)
        XCTAssertTrue(connection.retryOnWake)

        connection.status = ""
        wakeCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        try await waitUntil { connection.status == refused && connection.retryOnWake }
        XCTAssertFalse(connection.bound)
        XCTAssertTrue(server.requests.isEmpty)
    }

    private func enterLockedWaiting(_ harness: ConnectionUnlockHarness, _ connection: ConnectionModel) async throws {
        await harness.client.expireAccessForUnlockTest()
        try harness.dropStream()
        await harness.client.wakeReconnect()
        try await waitUntil { connection.streamStatus == .waitingForUnlock }
    }

    private func waitUntil(timeout: Duration = .seconds(5), _ ready: @escaping @MainActor () -> Bool) async throws {
        let deadline = ContinuousClock.now + timeout
        while ContinuousClock.now < deadline {
            if ready() { return }
            try await Task.sleep(for: .milliseconds(15))
        }
        XCTFail("Timed out waiting for ConnectionModel state")
    }
}

@MainActor
private final class ConnectionUnlockHarness {
    let server: LoopbackHTTPS
    let device = SoftwareDevice()
    let service: ScriptedService
    let client: ChecklistClient
    private let suite: String
    private let preferences: UserDefaults
    private let streams = Record<LoopbackHTTPS.Reply>()
    private let state = LockedNetworkState()
    private var models: [WatchModel] = []

    init() throws {
        server = try LoopbackHTTPS()
        service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        client = server.client(storage: MemoryVault(), device: device)
        suite = "ConnectionUnlockRecoveryTests." + UUID().uuidString
        preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        preferences.set(client.origin.description, forKey: "serverOrigin")
        let streams = self.streams
        let state = self.state
        service.install(on: server) { request, reply in
            switch request.path {
            case "/v1/events":
                streams.add(reply); reply.stream(); reply.write(ActivityFrame.ready("frontier")); return true
            case "/v1/auth/token/challenge" where state.isRevoked:
                reply.json(403, ["error": ["code": "REVOKED"]], headers: ["Cache-Control": "no-store"]); return true
            case "/v1/projects":
                reply.json(["data": ["projects": []]]); return true
            case "/v1/orchestrator":
                reply.json(["data": ["designation": NSNull()]]); return true
            case "/v1/tickets":
                reply.json(["data": ["tasks": [], "counts": [:], "facets": [:]]]); return true
            default: return false
            }
        }
    }

    var challengeCount: Int { server.requests.count { $0.path == "/v1/auth/token/challenge" } }
    func revokeNextChallenge() { state.revoke() }
    func dropStream() throws { try XCTUnwrap(streams.values.last).drop() }

    func pair() async throws {
        _ = try await client.probe()
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
    }

    func makeConnection(retryDelay: Duration = .seconds(10)) -> (ConnectionModel, WatchModel, NotificationCenter) {
        let wakeCenter = NotificationCenter()
        let watcher = WatchModel()
        let connection = ConnectionModel(
            windowSmoke: false, preferences: preferences, client: client,
            wakeNotifications: [
                (wakeCenter, .init("com.apple.screenIsUnlocked")),
                (wakeCenter, NSWorkspace.didWakeNotification),
                (wakeCenter, NSApplication.didBecomeActiveNotification),
            ], retryDelay: retryDelay
        )
        connection.watcher = watcher
        models.append(watcher)
        return (connection, watcher, wakeCenter)
    }

    func startConnected() async throws -> (ConnectionModel, WatchModel, NotificationCenter) {
        try await pair()
        let (connection, watcher, wakeCenter) = makeConnection()
        await connection.connect()
        let deadline = ContinuousClock.now + .seconds(5)
        while connection.streamStatus != .current && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(15))
        }
        XCTAssertEqual(connection.streamStatus, .current)
        return (connection, watcher, wakeCenter)
    }

    func cleanup() {
        preferences.removePersistentDomain(forName: suite)
        Task { await client.close() }
        server.close()
    }
}

private final class LockedNetworkState: @unchecked Sendable {
    private let lock = NSLock()
    private var revoked = false
    var isRevoked: Bool { lock.withLock { revoked } }
    func revoke() { lock.withLock { revoked = true } }
}

private extension ChecklistClient {
    func expireAccessForUnlockTest() { accessExpiry = .now }
}
