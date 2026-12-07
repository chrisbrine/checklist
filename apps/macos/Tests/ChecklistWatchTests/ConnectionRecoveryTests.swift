import ChecklistWatchCore
import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport

@MainActor
final class ConnectionRecoveryTests: XCTestCase {
    func testColdLaunchRetriesServiceProbeWithoutConnectClick() async throws {
        let fixture = try RecoveryFixture()
        defer { fixture.server.close() }
        try await fixture.pair()
        fixture.set(.launchUnavailable)
        let client = fixture.coldClient()
        let suite = "ConnectionRecoveryTests.ColdLaunch." + UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        preferences.set(client.origin.description, forKey: "serverOrigin")
        defer {
            preferences.removePersistentDomain(forName: suite)
            Task { await client.close() }
        }
        let connection = ConnectionModel(windowSmoke: false, preferences: preferences, client: client)
        connection.watcher = fixture.model
        XCTAssertTrue(connection.startupPending)
        let launch = Task { await connection.resume() }
        defer { launch.cancel() }
        try await waitForWatch { fixture.failedRequests.values == ["/v1/service"] }
        XCTAssertTrue(connection.startupPending)
        fixture.set(.restored)
        try await waitForWatch { connection.streamStatus == .current && fixture.model.available }
        XCTAssertFalse(connection.startupPending)
        XCTAssertTrue(connection.settingsClient === client)
        XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "restored")
        XCTAssertEqual(fixture.pairingCount, 1)
        XCTAssertEqual(fixture.service.refreshCount, 1)
    }

    func testColdLaunchExposesPermanentRefusalWithoutRetrying() async throws {
        let fixture = try RecoveryFixture()
        defer { fixture.server.close() }
        fixture.set(.launchDenied)
        let client = fixture.coldClient()
        let suite = "ConnectionRecoveryTests.ColdLaunchRefusal." + UUID().uuidString
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        preferences.set(client.origin.description, forKey: "serverOrigin")
        let connection = ConnectionModel(windowSmoke: false, preferences: preferences, client: client)
        await connection.resume()
        XCTAssertFalse(connection.startupPending)
        XCTAssertNil(connection.streamStatus)
        XCTAssertEqual(connection.status, "Access was refused or revoked.")
        XCTAssertEqual(fixture.failedRequests.values, ["/v1/service"])
        preferences.removePersistentDomain(forName: suite)
        await client.close()
    }

    func testQuietReplayRevalidatesVisiblePagesAfterOutage() async throws {
        let fixture = try RecoveryFixture()
        defer { fixture.server.close() }
        let watch = try await fixture.start()
        defer { watch.cancel() }

        try await fixture.disconnect()
        try await waitForWatch { !fixture.failedRequests.values.isEmpty }
        fixture.set(.restored)

        try await waitForWatch { fixture.model.status == .current }
        XCTAssertEqual(fixture.cursors.values, ["cursor=boot", "frontier"])
        XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "restored")
        XCTAssertEqual(fixture.model.projects.value?.first?.title, "restored")
        XCTAssertEqual(fixture.pairingCount, 1)
    }

    func testRefreshDuringExpiredAccessAndAfterRecovery() async throws {
        let fixture = try RecoveryFixture()
        defer { fixture.server.close() }
        let watch = try await fixture.start()
        defer { watch.cancel() }

        try await fixture.disconnect()
        await fixture.client.expireAccessForRecoveryTest()
        fixture.model.refresh()
        try await waitForWatch { fixture.model.continuationIssue != nil }
        XCTAssertEqual(fixture.model.continuationIssue, .stale)
        XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "initial")
        XCTAssertEqual(fixture.model.projects.value?.first?.title, "initial")

        fixture.set(.restored)
        try await waitForWatch { fixture.model.status == .current && fixture.model.canRefresh }
        XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "restored")
        fixture.set(.refreshed)
        fixture.model.refresh()
        try await waitForWatch { fixture.model.tickets.value?.tasks.first?.id.id == "refreshed" }
        XCTAssertEqual(fixture.model.projects.value?.first?.title, "refreshed")
        XCTAssertEqual(fixture.pairingCount, 1)
    }

    func testRetryReadWorksAfterRecovery() async throws {
        let fixture = try RecoveryFixture()
        defer { fixture.server.close() }
        let watch = try await fixture.start()
        defer { watch.cancel() }

        try await fixture.disconnect()
        await fixture.client.expireAccessForRecoveryTest()
        fixture.set(.badPage)
        try await waitForWatch { fixture.model.status == .current }
        try await waitForWatch { fixture.model.tickets.value == nil && !fixture.model.tickets.isLoading }
        XCTAssertTrue(fixture.model.canRefresh)

        fixture.set(.restored)
        fixture.model.refresh()
        try await waitForWatch { fixture.model.tickets.value?.tasks.first?.id.id == "restored" }
        XCTAssertEqual(fixture.pairingCount, 1)
    }

    func testConnectToSameOriginKeepsTheActiveClient() async throws {
        let fixture = try RecoveryFixture()
        defer { fixture.server.close() }
        try await fixture.pair()
        let suite = "ConnectionRecoveryTests.\(UUID().uuidString)"
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer {
            preferences.removePersistentDomain(forName: suite)
            Task { await fixture.client.close() }
        }
        let connection = ConnectionModel(windowSmoke: false, preferences: preferences, client: fixture.client)
        connection.originText = fixture.client.origin.description
        connection.watcher = fixture.model
        await connection.connect()
        try await waitForWatch { connection.streamStatus == .current }

        try fixture.dropStream()
        try await waitForWatch { connection.streamStatus == .stale }
        fixture.model.connectionStatus(.stale)
        await connection.connect()
        XCTAssertTrue(fixture.model.client === fixture.client)
        XCTAssertTrue(connection.bound)

        fixture.set(.restored)
        try await waitForWatch { connection.streamStatus == .current }
        XCTAssertTrue(connection.settingsClient === fixture.client)
        XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "restored")
        XCTAssertEqual(fixture.pairingCount, 1)
    }

    func testReconnectRetriesRefreshAfterChallengeFails() async throws {
        let fixture = try RecoveryFixture()
        defer { fixture.server.close() }
        let watch = try await fixture.start()
        defer { watch.cancel() }

        try await fixture.disconnect()
        await fixture.client.expireAccessForRecoveryTest()
        fixture.set(.refreshUnavailable)
        try await waitForWatch { fixture.failedRequests.values.contains("/v1/auth/token/challenge") }
        fixture.set(.restored)

        try await waitForWatch { fixture.model.status == .current }
        XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "restored")
        XCTAssertEqual(fixture.service.refreshCount, 1)
        XCTAssertEqual(fixture.pairingCount, 1)
    }
}

@MainActor
private struct RecoveryFixture {
    enum Phase: String, Sendable { case initial, offline, launchUnavailable, launchDenied, refreshUnavailable, restored, refreshed, badPage }

    let server: LoopbackHTTPS
    let service: ScriptedService
    let client: ChecklistClient
    let model = WatchModel()
    let cursors = Record<String>()
    let failedRequests = Record<String>()
    private let phases = Record<Phase>()
    private let streams = Record<LoopbackHTTPS.Reply>()
    private let device = SoftwareDevice()
    private let vault = MemoryVault()

    init() throws {
        server = try LoopbackHTTPS()
        service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        client = server.client(storage: vault, device: device)
        set(.initial)
        service.install(on: server) { [phases, streams, cursors, failedRequests] request, reply in
            let phase = phases.values.last ?? .initial
            if phase == .offline {
                failedRequests.add(request.path)
                reply.drop()
                return true
            }
            if [.launchUnavailable, .launchDenied].contains(phase), request.path == "/v1/service" {
                failedRequests.add(request.path)
                if phase == .launchDenied { reply.json(403, ["error": ["code": "FORBIDDEN"]]) }
                else { reply.json(503, ["error": ["code": "SERVICE_UNAVAILABLE"]]) }
                return true
            }
            if phase == .refreshUnavailable, request.path == "/v1/auth/token/challenge" {
                failedRequests.add(request.path)
                reply.drop()
                return true
            }
            switch request.path {
            case "/v1/events":
                cursors.add(request.headers["last-event-id"] ?? request.query ?? "")
                streams.add(reply)
                reply.stream()
                reply.write(ActivityFrame.ready("frontier"))
            case "/v1/projects":
                reply.json(["data": ["projects": [["id": "p", "name": phase.rawValue]]]])
            case "/v1/orchestrator":
                reply.json(["data": ["designation": NSNull()]])
            case "/v1/tickets":
                if phase == .badPage { reply.json(["data": [:]]) }
                else {
                    reply.json(WatchFixture.page(tasks: [WatchFixture.record(phase.rawValue, "p", "active")],
                                                cursors: .init(next: "next")))
                }
            default: return false
            }
            return true
        }
    }

    func coldClient() -> ChecklistClient { server.client(storage: vault, device: device) }

    var pairingCount: Int { server.requests.count { $0.path == "/v1/auth/owner/pair/finish" } }

    func set(_ phase: Phase) { phases.add(phase) }

    func pair() async throws {
        _ = try await client.probe()
        device.permit(3)
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
    }

    func start() async throws -> Task<Void, Error> {
        try await pair()
        let watch = Task {
            try await client.watchWithReconnect { bootstrap, changes, generation in
                try await model.reconcile(bootstrap, changes: changes, generation: generation, client: client)
            } status: { phase in
                await model.connectionStatus(phase)
            }
        }
        do { try await waitForWatch { model.status == .current } }
        catch { watch.cancel(); throw error }
        return watch
    }

    func disconnect() async throws {
        try dropStream()
        try await waitForWatch { model.status == .stale }
    }

    func dropStream() throws {
        set(.offline)
        try XCTUnwrap(streams.values.last).drop()
    }
}

extension ChecklistClient {
    fileprivate func expireAccessForRecoveryTest() { accessExpiry = .now }
}
