@testable import ChecklistTestFixtures
import AppKit
import ChecklistTestViews
import Foundation
import SwiftUI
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
        try await waitForState { connection.streamStatus == .current && watcher.status == .current }
        XCTAssertTrue(connection.client === harness.client, "Recovery must reuse existing ChecklistClient")
        XCTAssertTrue(connection.settingsClient === harness.client)
        XCTAssertEqual(connection.status, "Connected")
        XCTAssertEqual(harness.challengeCount, 1); XCTAssertEqual(harness.service.refreshCount, 1)
    }

    func testManualReconnectAndDefaultWakeNotificationsAndRevocationFailClosed() async throws {
        let names = Set(ConnectionWakeObserver.defaultNotifications.map(\.1))
        for expected in [Notification.Name("com.apple.screenIsUnlocked"), NSWorkspace.screensDidWakeNotification,
                         NSWorkspace.didWakeNotification, NSApplication.didBecomeActiveNotification] {
            XCTAssertTrue(names.contains(expected))
        }
        let harness = try ConnectionUnlockHarness()
        defer { harness.cleanup() }
        let (connection, _, wakeCenter) = try await harness.startConnected()
        defer { connection.watchTask?.cancel() }
        try await enterLockedWaiting(harness, connection)
        harness.device.permit(); connection.reconnect()
        try await waitForState { connection.streamStatus == .current }
        XCTAssertTrue(connection.client === harness.client); XCTAssertEqual(harness.service.refreshCount, 1)
        harness.revokeNextChallenge()
        try await enterLockedWaiting(harness, connection)
        harness.device.permit()
        wakeCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        try await waitForState { connection.streamStatus == .revoked && connection.watchTask == nil }
        let requestsAtRevoke = harness.server.requests.count
        wakeCenter.post(name: NSApplication.didBecomeActiveNotification, object: nil)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(harness.server.requests.count, requestsAtRevoke, "Revoked client must not auto-retry on wake")
    }

    func testFailedReconnectIsTriedAgainOnWakeAndByItself() async throws {
        try await assertFirstFailureRetries(
            startFailure: { $0.server.cutHandshakes(true) },
            connect: { await $0.connect(); await $0.connect() },
            recover: { $0.server.cutHandshakes(false) }
        )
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
                                         wakeNotifications: [(wakeCenter, NSWorkspace.didWakeNotification)], retryDelay: .milliseconds(40))
        let refused = "The certificate or server name could not be verified by macOS."
        await connection.resume()
        XCTAssertEqual(connection.status, refused); XCTAssertTrue(connection.retryOnWake)
        connection.status = ""
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(connection.status, "", "Certificate failure waits for wake instead of a timer")
        wakeCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        try await waitForState { connection.status == refused && connection.retryOnWake }
        XCTAssertFalse(connection.bound); XCTAssertTrue(server.requests.isEmpty)
    }

    fileprivate func enterLockedWaiting(_ harness: ConnectionUnlockHarness, _ connection: ConnectionModel) async throws {
        harness.device.setScreenLocked(true)
        await harness.client.expireAccessForUnlockTest(); try harness.dropStream(); await harness.client.wakeReconnect()
        try await waitForState { connection.streamStatus == .waitingForUnlock }
    }
}

@MainActor
final class ConnectionReconnectPolishTests: XCTestCase {
    func testUnlockedKeyErrorReplacesWaitForUnlockText() async throws {
        let harness = try ConnectionUnlockHarness()
        defer { harness.cleanup() }
        let (connection, watcher, wakeCenter) = try await harness.startConnected()
        defer { connection.watchTask?.cancel() }
        harness.device.setScreenLocked(true)
        await harness.client.expireAccessForUnlockTest(); try harness.dropStream(); await harness.client.wakeReconnect()
        try await waitForState { connection.streamStatus == .waitingForUnlock }
        XCTAssertEqual(connection.status, "Waiting for this Mac to unlock to reconnect.")
        harness.device.setScreenLocked(false)
        wakeCenter.post(name: .init("com.apple.screenIsUnlocked"), object: nil)
        try await waitForState { connection.watchTask == nil && connection.streamStatus == .stale }
        XCTAssertEqual(connection.status, "Checklist could not use this Mac’s Secure Enclave key.")
        XCTAssertEqual(watcher.status, .stale); XCTAssertEqual(harness.challengeCount, 0)
    }

    func testUnreadableFirstReplyRetriesOnTimerAndWakeWhileOwnerFailuresWait() async throws {
        try await assertFirstFailureRetries(
            startFailure: { $0.setServiceMode(.html) },
            connect: { await $0.connect(); XCTAssertEqual($0.status, "Checklist could not verify the server response.") },
            recover: { $0.setServiceMode(.normal) }
        )
        let harness = try ConnectionUnlockHarness()
        defer { harness.cleanup() }
        try await harness.pair()
        let (connection, _, wakeCenter) = harness.makeConnection(retryDelay: .milliseconds(40))
        for trigger in [{ harness.setServiceMode(.forbidden) }, { harness.setServiceMode(.replacedIdentity) },
                        { harness.setServiceMode(.normal); try? harness.corruptPinnedOrigin() }] {
            trigger()
            await connection.connect()
            XCTAssertFalse(connection.retryOnWake)
            let count = harness.server.requests.count
            wakeCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
            try await Task.sleep(for: .milliseconds(100))
            XCTAssertEqual(harness.server.requests.count, count)
        }
    }

    func testServerAddressStaysEditableDuringAutomaticTryAndEditStopsRetries() async throws {
        let harness = try ConnectionUnlockHarness()
        defer { harness.cleanup() }
        let (connection, _, wakeCenter) = harness.makeConnection(retryDelay: .milliseconds(40))
        harness.server.cutHandshakes(true); await connection.connect()
        harness.setServiceMode(.hold); harness.server.cutHandshakes(false)
        try await waitForState { connection.retryingAutomatically && harness.heldService.values.count == 1 }
        let view = HostedView(ConnectionView(connection: connection))
        defer { view.close() }
        XCTAssertTrue(view.views(NSTextField.self).contains { $0.isEnabled && $0.isEditable })
        connection.originText += "0"
        XCTAssertFalse(connection.retryingAutomatically); XCTAssertFalse(connection.retryOnWake)
        harness.heldService.values.first?.json(503, [:])
        wakeCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        try await Task.sleep(for: .milliseconds(120))
        XCTAssertEqual(harness.heldService.values.count, 1)
        XCTAssertNil(connection.watchTask); XCTAssertTrue(connection.client === harness.client)
    }

    func testLiveCertificateFailureRetriesConnectedAddressAndShowsOfflineReconnect() async throws {
        let harness = try ConnectionUnlockHarness(); let other = try LoopbackHTTPS()
        defer { harness.cleanup(); other.close() }
        let (connection, watcher, wakeCenter) = try await harness.startConnected()
        defer { connection.watchTask?.cancel() }
        let view = HostedView(ObservedOfflineShell(connection: connection, watcher: watcher))
        defer { view.close() }
        try await view.wait("connected sidebar") { view.shows("Connected") && view.isEnabled("Refresh service") }
        connection.originText = other.directOrigin.description
        try harness.server.useSecondIdentity(true); try harness.dropStream()
        try await waitForState { connection.watchTask == nil && connection.streamStatus == .stale && watcher.status == .stale }
        XCTAssertEqual(connection.status, "The certificate or server name could not be verified by macOS.")
        XCTAssertTrue(connection.retryOnWake)
        try await view.wait("offline banner and Reconnect button") {
            view.shows("Offline. Displayed information may be out of date.") && view.shows(connection.status) && view.isEnabled("Reconnect")
        }
        try harness.server.useSecondIdentity(false)
        wakeCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        try await waitForState { connection.streamStatus == .current && watcher.status == .current }
        XCTAssertTrue(connection.client === harness.client); XCTAssertTrue(other.requests.isEmpty)
        XCTAssertEqual(connection.originText, other.directOrigin.description)
    }
}

@MainActor
fileprivate func assertFirstFailureRetries(
    startFailure: (ConnectionUnlockHarness) -> Void, connect: (ConnectionModel) async -> Void,
    recover: (ConnectionUnlockHarness) -> Void
) async throws {
    for (delay, wakes) in [(Duration.seconds(60), true), (.milliseconds(50), false)] {
        let harness = try ConnectionUnlockHarness()
        defer { harness.cleanup() }
        try await harness.pair()
        let (connection, watcher, wakeCenter) = harness.makeConnection(retryDelay: delay)
        defer { connection.watchTask?.cancel() }
        startFailure(harness)
        await connect(connection)
        XCTAssertNil(connection.watchTask); XCTAssertTrue(connection.retryOnWake)
        recover(harness); harness.device.permit()
        if wakes { wakeCenter.post(name: NSWorkspace.didWakeNotification, object: nil) }
        try await waitForState { connection.streamStatus == .current && watcher.status == .current }
    }
}

@MainActor
fileprivate func waitForState(timeout: Duration = .seconds(5), _ ready: @escaping @MainActor () -> Bool) async throws {
    let deadline = ContinuousClock.now + timeout
    while ContinuousClock.now < deadline {
        if ready() { return }
        try await Task.sleep(for: .milliseconds(15))
    }
    XCTFail("Timed out waiting for ConnectionModel state")
}

fileprivate enum ServiceMode: Sendable { case normal, html, forbidden, replacedIdentity, hold }

@MainActor
fileprivate final class ConnectionUnlockHarness {
    let server: LoopbackHTTPS
    let device = SoftwareDevice()
    let service: ScriptedService
    let client: ChecklistClient
    let heldService = Record<LoopbackHTTPS.Reply>()
    private let vault = MemoryVault()
    private let suite: String
    private let preferences: UserDefaults
    private let streams = Record<LoopbackHTTPS.Reply>()
    private let state = LockedNetworkState()
    private var models: [WatchModel] = []

    init() throws {
        server = try LoopbackHTTPS()
        service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        client = server.client(storage: vault, device: device)
        suite = "ConnectionUnlockRecoveryTests." + UUID().uuidString
        preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        preferences.set(client.origin.description, forKey: "serverOrigin")
        let (streams, state, held, origin, incarnation) = (self.streams, self.state, self.heldService, server.directOrigin.description, service.incarnation)
        service.install(on: server) { request, reply in
            switch request.path {
            case "/v1/service": return Self.replyService(state.mode, reply: reply, held: held, origin: origin, incarnation: incarnation)
            case "/v1/events": streams.add(reply); reply.stream(); reply.write(ActivityFrame.ready("frontier")); return true
            case "/v1/auth/token/challenge" where state.isRevoked:
                reply.json(403, ["error": ["code": "REVOKED"]], headers: ["Cache-Control": "no-store"]); return true
            case "/v1/projects": reply.json(["data": ["projects": []]]); return true
            case "/v1/orchestrator": reply.json(["data": ["designation": NSNull()]]); return true
            case "/v1/tickets": reply.json(["data": ["tasks": [], "counts": [:], "facets": [:]]]); return true
            default: return false
            }
        }
    }

    private nonisolated static func replyService(
        _ mode: ServiceMode, reply: LoopbackHTTPS.Reply, held: Record<LoopbackHTTPS.Reply>, origin: String, incarnation: String
    ) -> Bool {
        switch mode {
        case .normal: return false
        case .html: reply.send(200, bytes: Data("<html>proxy</html>".utf8), headers: ["Content-Type": "text/html"]); return true
        case .forbidden: reply.json(403, ["error": ["code": "REVOKED"]]); return true
        case .replacedIdentity:
            reply.json(["data": ["server_id": UUID().uuidString.lowercased(), "incarnation": incarnation, "authority_epoch": 1,
                                 "version": "mock-5c", "capabilities": ["owner_pairing", "events"], "transfer_origin": origin]]); return true
        case .hold: held.add(reply); return true
        }
    }

    var challengeCount: Int { server.requests.count { $0.path == "/v1/auth/token/challenge" } }
    func revokeNextChallenge() { state.revoke() }
    func setServiceMode(_ mode: ServiceMode) { state.setMode(mode) }
    func corruptPinnedOrigin() throws {
        let wrong = try OwnerInstallation(origin: ServerOrigin("https://other.invalid"), serverID: service.serverID,
                                          incarnation: service.incarnation, authorityEpoch: "1")
        try vault.update("pin:" + client.origin.description) { _ in try JSONEncoder().encode(wrong) }
    }
    func dropStream() throws { try XCTUnwrap(streams.values.last).drop() }

    func pair() async throws {
        _ = try await client.probe(); device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
    }
    func makeConnection(retryDelay: Duration = .seconds(10)) -> (ConnectionModel, WatchModel, NotificationCenter) {
        let (wakeCenter, watcher) = (NotificationCenter(), WatchModel())
        let connection = ConnectionModel(
            windowSmoke: false, preferences: preferences, client: client,
            wakeNotifications: [(wakeCenter, .init("com.apple.screenIsUnlocked")),
                                (wakeCenter, NSWorkspace.didWakeNotification),
                                (wakeCenter, NSApplication.didBecomeActiveNotification)], retryDelay: retryDelay
        )
        connection.watcher = watcher; models.append(watcher)
        return (connection, watcher, wakeCenter)
    }
    func startConnected() async throws -> (ConnectionModel, WatchModel, NotificationCenter) {
        try await pair()
        let (connection, watcher, wakeCenter) = makeConnection()
        await connection.connect()
        try await waitForState { connection.streamStatus == .current }
        return (connection, watcher, wakeCenter)
    }
    func cleanup() { preferences.removePersistentDomain(forName: suite); Task { await client.close() }; server.close() }
}

private final class LockedNetworkState: @unchecked Sendable {
    private let lock = NSLock()
    private var revoked = false
    private var serviceMode: ServiceMode = .normal
    var isRevoked: Bool { lock.withLock { revoked } }
    var mode: ServiceMode { lock.withLock { serviceMode } }
    func revoke() { lock.withLock { revoked = true } }
    func setMode(_ mode: ServiceMode) { lock.withLock { serviceMode = mode } }
}

private struct ObservedOfflineShell: View {
    let connection: ConnectionModel
    let watcher: WatchModel
    var body: some View {
        HStack {
            WorkspaceSidebar(watcher: watcher, destination: .tickets, inboxCount: 0, connectionLabel: connection.status) { _, _ in }
            SharedTicketsView(watcher: watcher, preferences: TicketPagePreferences(window: nil, defaults: .standard),
                              events: connection.desktopEvents)
        }
    }
}

private extension ChecklistClient { func expireAccessForUnlockTest() { accessExpiry = .now } }
