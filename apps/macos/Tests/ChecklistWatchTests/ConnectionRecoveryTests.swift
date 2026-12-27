@testable import ChecklistWatchCore
import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport

@MainActor
final class ConnectionRecoveryTests: XCTestCase {
    private func withConnection(_ name: String, client: ChecklistClient, saveOrigin: Bool = false,
                                _ body: @MainActor (ConnectionModel) async throws -> Void) async throws {
        let suite = "ConnectionRecoveryTests.\(name).\(UUID().uuidString)"
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        if saveOrigin { preferences.set(client.origin.description, forKey: "serverOrigin") }
        defer { preferences.removePersistentDomain(forName: suite); Task { await client.close() } }
        try await body(ConnectionModel(windowSmoke: false, preferences: preferences, client: client))
    }
    private func withStartedFixture(extraProject: Bool = false,
                                    _ body: @MainActor (RecoveryFixture, Task<Void, Error>) async throws -> Void) async throws {
        let fixture = try RecoveryFixture(includeExtraProject: extraProject); defer { fixture.server.close() }
        let watch = try await fixture.start(); defer { watch.cancel() }
        try await body(fixture, watch)
    }
    private func triggerStream401(_ fixture: RecoveryFixture, phase: RecoveryPhase) async throws {
        XCTAssertEqual(fixture.model.projects.value?.map(\.id.id), ["p", "q"])
        fixture.set(phase); try fixture.closeStream(); await fixture.client.wakeReconnect()
    }
    private func assertDenied<T>(_ load: WatchLoad<T>, line: UInt = #line) {
        if case .failed(.denied) = load { return }; XCTFail("Expected denied load state", line: line)
    }

    func testColdLaunchRetriesServiceProbeWithoutConnectClick() async throws {
        let fixture = try RecoveryFixture(); defer { fixture.server.close() }
        try await fixture.pair(); fixture.set(.launchUnavailable)
        let client = fixture.coldClient()
        try await withConnection("ColdLaunch", client: client, saveOrigin: true) { connection in
            connection.watcher = fixture.model
            XCTAssertTrue(connection.startupPending)
            let launch = Task { await connection.resume() }; defer { launch.cancel() }
            try await waitForWatch { fixture.failedRequests.values == ["/v1/service"] }
            XCTAssertTrue(connection.startupPending)
            fixture.set(.restored)
            try await waitForWatch { connection.streamStatus == .current && fixture.model.available }
            XCTAssertFalse(connection.startupPending)
            XCTAssertTrue(connection.settingsClient === client)
            XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "restored")
            XCTAssertEqual(fixture.pairingCount, 1); XCTAssertEqual(fixture.service.refreshCount, 1)
        }
    }

    func testColdLaunchExposesPermanentRefusalWithoutRetrying() async throws {
        let fixture = try RecoveryFixture(); defer { fixture.server.close() }
        fixture.set(.launchDenied)
        try await withConnection("ColdLaunchRefusal", client: fixture.coldClient(), saveOrigin: true) { connection in
            await connection.resume()
            XCTAssertFalse(connection.startupPending); XCTAssertNil(connection.streamStatus)
            XCTAssertEqual(connection.status, "Access was refused or revoked.")
            XCTAssertEqual(fixture.failedRequests.values, ["/v1/service"])
        }
    }

    func testQuietReplayRevalidatesVisiblePagesAfterOutage() async throws {
        try await withStartedFixture { fixture, _ in
            try await fixture.disconnect()
            try await waitForWatch { !fixture.failedRequests.values.isEmpty }
            fixture.set(.restored)
            try await waitForWatch { fixture.model.status == .current }
            XCTAssertEqual(fixture.cursors.values, ["cursor=boot", "frontier"])
            XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "restored")
            XCTAssertEqual(fixture.model.projects.value?.first?.title, "restored")
            XCTAssertEqual(fixture.pairingCount, 1)
        }
    }

    func testRefreshDuringExpiredAccessAndAfterRecovery() async throws {
        try await withStartedFixture { fixture, _ in
            try await fixture.disconnect(); await fixture.client.expireAccessForRecoveryTest()
            fixture.model.refresh()
            try await waitForWatch { fixture.model.continuationIssue != nil }
            XCTAssertEqual(fixture.model.continuationIssue, .stale)
            XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "initial")
            XCTAssertEqual(fixture.model.projects.value?.first?.title, "initial")
            fixture.set(.restored)
            try await waitForWatch { fixture.model.status == .current && fixture.model.canRefresh }
            XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "restored")
            fixture.set(.refreshed); fixture.model.refresh()
            try await waitForWatch { fixture.model.tickets.value?.tasks.first?.id.id == "refreshed" }
            XCTAssertEqual(fixture.model.projects.value?.first?.title, "refreshed")
            XCTAssertEqual(fixture.pairingCount, 1)
        }
    }

    func testRetryReadWorksAfterRecovery() async throws {
        try await withStartedFixture { fixture, _ in
            try await fixture.disconnect(); await fixture.client.expireAccessForRecoveryTest()
            fixture.set(.badPage)
            try await waitForWatch { fixture.model.status == .current }
            try await waitForWatch { fixture.model.tickets.value == nil && !fixture.model.tickets.isLoading }
            XCTAssertTrue(fixture.model.canRefresh)
            fixture.set(.restored); fixture.model.refresh()
            try await waitForWatch { fixture.model.tickets.value?.tasks.first?.id.id == "restored" }
            XCTAssertEqual(fixture.pairingCount, 1)
        }
    }

    func testConnectToSameOriginKeepsTheActiveClient() async throws {
        let fixture = try RecoveryFixture(); defer { fixture.server.close() }
        try await fixture.pair()
        try await withConnection("SameOrigin", client: fixture.client) { connection in
            connection.originText = fixture.client.origin.description; connection.watcher = fixture.model
            await connection.connect()
            try await waitForWatch { connection.streamStatus == .current }
            try fixture.dropStream()
            try await waitForWatch { connection.streamStatus == .stale }
            fixture.model.connectionStatus(.stale)
            await connection.connect()
            XCTAssertTrue(fixture.model.client === fixture.client); XCTAssertTrue(connection.bound)
            fixture.set(.restored)
            try await waitForWatch { connection.streamStatus == .current }
            XCTAssertTrue(connection.settingsClient === fixture.client)
            XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "restored")
            XCTAssertEqual(fixture.pairingCount, 1)
        }
    }

    func testReconnectRetriesRefreshAfterChallengeFails() async throws {
        try await withStartedFixture { fixture, _ in
            try await fixture.disconnect(); await fixture.client.expireAccessForRecoveryTest()
            fixture.set(.refreshUnavailable)
            try await waitForWatch { fixture.failedRequests.values.contains("/v1/auth/token/challenge") }
            fixture.set(.restored)
            try await waitForWatch { fixture.model.status == .current }
            XCTAssertEqual(fixture.model.tickets.value?.tasks.first?.id.id, "restored")
            XCTAssertEqual(fixture.service.refreshCount, 1); XCTAssertEqual(fixture.pairingCount, 1)
        }
    }

    func testEventStream401RecoveryReloadsAuthorizedProjects() async throws {
        try await withStartedFixture(extraProject: true) { fixture, _ in
            try await triggerStream401(fixture, phase: .eventUnauthorized)
            try await waitForWatch { Array(fixture.statuses.values.suffix(2)) == [.authenticationRequired, .current] }
            XCTAssertEqual(fixture.model.status, .current); XCTAssertTrue(fixture.model.available)
            XCTAssertEqual(fixture.model.projects.value?.map(\.id.id), ["p"])
            XCTAssertEqual(fixture.model.projects.value?.first?.title, "restored")
            XCTAssertEqual(fixture.model.tickets.value?.tasks.map(\.id.id), ["restored"])
            XCTAssertTrue(fixture.server.requests.contains { $0.path == "/v1/auth/owner/reauth/finish" })
            XCTAssertEqual(fixture.pairingCount, 1)
        }
    }

    func testEventStream401LeavesNoStaleRowsWhenAccessStaysRevoked() async throws {
        try await withStartedFixture(extraProject: true) { fixture, watch in
            try await triggerStream401(fixture, phase: .revokedAfter401)
            do { try await watch.value; XCTFail("Expected revoked watch failure") } catch ClientError.revoked {}
            XCTAssertEqual(fixture.model.status, .revoked); XCTAssertFalse(fixture.model.available)
            XCTAssertEqual(Array(fixture.statuses.values.suffix(2)), [.authenticationRequired, .revoked])
            assertDenied(fixture.model.projects); assertDenied(fixture.model.tickets)
            let projectReads = fixture.server.requests.count { $0.path == "/v1/projects" }
            fixture.model.refresh(); await fixture.model.action?.value
            XCTAssertEqual(fixture.server.requests.count { $0.path == "/v1/projects" }, projectReads)
            assertDenied(fixture.model.projects)
        }
    }
}

private enum RecoveryPhase: String, Sendable {
    case initial, offline, launchUnavailable, launchDenied, refreshUnavailable
    case eventUnauthorized, reauthRestored, revokedAfter401, restored, refreshed, badPage
}

private struct RecoveryRouter: Sendable {
    let phases = Record<RecoveryPhase>(), streams = Record<LoopbackHTTPS.Reply>()
    let cursors = Record<String>(), failedRequests = Record<String>(), includeExtraProject: Bool

    func handle(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let phase = phases.values.last ?? .initial
        return handleFault(phase, request, reply) || handleProjection(phase, request, reply)
    }
    private func fail(_ reply: LoopbackHTTPS.Reply, _ status: Int, _ code: String) -> Bool {
        reply.json(status, ["error": ["code": code]]); return true
    }
    private func handleFault(_ phase: RecoveryPhase, _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        if phase == .offline { failedRequests.add(request.path); reply.drop(); return true }
        if [.launchUnavailable, .launchDenied].contains(phase), request.path == "/v1/service" {
            failedRequests.add(request.path)
            return fail(reply, phase == .launchDenied ? 403 : 503, phase == .launchDenied ? "FORBIDDEN" : "SERVICE_UNAVAILABLE")
        }
        if phase == .refreshUnavailable, request.path == "/v1/auth/token/challenge" { failedRequests.add(request.path); reply.drop(); return true }
        return handleAuthFault(phase, request, reply)
    }
    private func handleAuthFault(_ phase: RecoveryPhase, _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        if phase == .eventUnauthorized, request.path == "/v1/events" { phases.add(.reauthRestored); return fail(reply, 401, "UNAUTHORIZED") }
        if phase == .reauthRestored, request.path == "/v1/auth/token/challenge" { return fail(reply, 401, "UNAUTHORIZED") }
        if phase == .revokedAfter401, ["/v1/events", "/v1/auth/token/challenge"].contains(request.path) { return fail(reply, 401, "UNAUTHORIZED") }
        if phase == .revokedAfter401, request.path == "/v1/auth/owner/reauth/challenge" { return fail(reply, 403, "FORBIDDEN") }
        return false
    }
    private func handleProjection(_ phase: RecoveryPhase, _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let label = phase == .reauthRestored ? "restored" : phase.rawValue
        switch request.path {
        case "/v1/events":
            cursors.add(request.headers["last-event-id"] ?? request.query ?? "")
            streams.add(reply); reply.stream(); reply.write(ActivityFrame.ready("frontier"))
        case "/v1/projects":
            var rows = [["id": "p", "name": label]]
            if includeExtraProject && phase == .initial { rows.append(["id": "q", "name": "revoked"]) }
            reply.json(["data": ["projects": rows]])
        case "/v1/orchestrator": reply.json(["data": ["designation": NSNull()]])
        case "/v1/tickets":
            if phase == .badPage { reply.json(["data": [:]]) }
            else { reply.json(WatchFixture.page(tasks: [WatchFixture.record(label, "p", "active")], cursors: .init(next: "next"))) }
        default: return false
        }
        return true
    }
}

@MainActor
private struct RecoveryFixture {
    let server: LoopbackHTTPS, service: ScriptedService, client: ChecklistClient
    let model = WatchModel(), statuses = Record<StreamStatus>()
    private let router: RecoveryRouter, device = SoftwareDevice(), vault = MemoryVault()
    var cursors: Record<String> { router.cursors }
    var failedRequests: Record<String> { router.failedRequests }
    var pairingCount: Int { server.requests.count { $0.path == "/v1/auth/owner/pair/finish" } }

    init(includeExtraProject: Bool = false) throws {
        server = try LoopbackHTTPS()
        service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        client = server.client(storage: vault, device: device)
        router = RecoveryRouter(includeExtraProject: includeExtraProject)
        set(.initial)
        let router = self.router
        service.install(on: server) { router.handle($0, $1) }
    }
    func coldClient() -> ChecklistClient { server.client(storage: vault, device: device) }
    func set(_ phase: RecoveryPhase) { router.phases.add(phase) }
    func pair() async throws {
        _ = try await client.probe(); device.permit(4)
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
    }
    func start() async throws -> Task<Void, Error> {
        try await pair(); let statuses = self.statuses
        let watch = Task {
            try await client.watchWithReconnect { bootstrap, changes, generation in
                try await model.reconcile(bootstrap, changes: changes, generation: generation, client: client)
            } status: { phase in await model.connectionStatus(phase); statuses.add(phase) }
        }
        do { try await waitForWatch { model.status == .current } } catch { watch.cancel(); throw error }
        return watch
    }
    func disconnect() async throws { try dropStream(); try await waitForWatch { model.status == .stale } }
    func dropStream() throws { set(.offline); try closeStream() }
    func closeStream() throws { try XCTUnwrap(router.streams.values.last).drop() }
}

extension ChecklistClient {
    fileprivate func expireAccessForRecoveryTest() { accessExpiry = .now }
}
