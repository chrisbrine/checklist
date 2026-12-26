@testable import ChecklistTestFixtures
import CryptoKit
import Foundation
import Security
import XCTest
@testable import ChecklistTransport

final class OwnerSigningRecoveryTests: XCTestCase, @unchecked Sendable {
    func testProactiveAndExpiredRecoveryStayAliveWhileLockedWithoutChallengeSpam() async throws {
        try await withWatchingFixture { fixture, client, phases, _ in
            await client.setAccessExpiryForLockTest(.now + .seconds(30))
            try XCTUnwrap(fixture.streams.values.last).write(ActivityFrame.heartbeat)
            try await waitForCondition { await client.hasDeferredProactiveRefreshForLockTest() }
            XCTAssertEqual(fixture.challengeCount, 0, "Proactive refresh while locked must not spam challenges")
            XCTAssertEqual(phases.values.last, .current)

            await client.setAccessExpiryForLockTest(.now)
            try XCTUnwrap(fixture.streams.values.last).drop()
            await client.wakeReconnect()
            try await waitForCondition { phases.values.last == .waitingForUnlock }
            try await Task.sleep(for: .milliseconds(350))
            XCTAssertEqual(fixture.challengeCount, 0, "Locked recovery loop must not spam unconsumed auth challenges")

            fixture.device.permit()
            await client.wakeReconnect()
            try await waitForCondition { phases.values.last == .current }
            XCTAssertEqual(fixture.challengeCount, 1)
            XCTAssertEqual(fixture.service.refreshCount, 1)
            XCTAssertEqual(fixture.cursors.values, ["cursor=boot", "frontier"])
        }
    }

    func testMidFlightSigningUnavailableStaysAliveAndRecoversOnWake() async throws {
        try await withWatchingFixture { fixture, client, phases, _ in
            fixture.device.passNextPreflightWhileLocked()
            fixture.failNextEventUnauthorized()
            try XCTUnwrap(fixture.streams.values.last).drop()
            await client.wakeReconnect()
            try await waitForCondition { phases.values.last == .waitingForUnlock }
            try await Task.sleep(for: .milliseconds(350))
            XCTAssertEqual(fixture.challengeCount, 1, "Mid-flight lock issues at most one challenge before waiting")
            XCTAssertEqual(fixture.service.refreshCount, 0)

            fixture.device.permit()
            await client.wakeReconnect()
            try await waitForCondition { phases.values.last == .current }
            XCTAssertEqual(fixture.challengeCount, 2)
            XCTAssertEqual(fixture.service.refreshCount, 1)
        }
    }

    func testWakeBeforeExpiryRunsDeferredProactiveRefreshWithoutDroppingStream() async throws {
        try await withWatchingFixture { fixture, client, phases, _ in
            await client.setAccessExpiryForLockTest(.now + .seconds(30))
            try XCTUnwrap(fixture.streams.values.last).write(ActivityFrame.heartbeat)
            try await waitForCondition { await client.hasDeferredProactiveRefreshForLockTest() }
            XCTAssertEqual(fixture.service.refreshCount, 0)

            fixture.device.permit()
            await client.wakeReconnect()
            try await waitForCondition { fixture.service.refreshCount == 1 }
            XCTAssertEqual(phases.values, [.resynchronizing, .current])
            XCTAssertEqual(fixture.cursors.values, ["cursor=boot"])
        }
    }

    func testExpiredRefreshFallbackToReauthenticateSucceedsWhileConcurrentRefreshFinishes() async throws {
        let fixture = try LockedRecoveryFixture()
        defer { fixture.server.close() }
        let client = try await fixture.pairedClient()
        defer { Task { await client.close() } }
        fixture.rejectRefreshChallengeWith401()
        fixture.device.permit(2)
        async let concurrent: Void = client.refresh()
        try await client.restoreOwnerAccess()
        do { try await concurrent } catch ClientError.pairingRequired {}
        XCTAssertEqual(fixture.server.requests.count { $0.path == "/v1/auth/owner/reauth/finish" }, 1)
    }

    func testCutHandshakeKeepsWatchAliveUntilTheServerAnswersAgain() async throws {
        try await withWatchingFixture { fixture, client, phases, watch in
            fixture.server.cutHandshakes(true)
            do { _ = try await client.probe(); XCTFail("The handshake must fail") }
            catch let error as ClientError { XCTAssertEqual(error, .offline) }
            try XCTUnwrap(fixture.streams.values.last).drop()
            // Every wake starts one more attempt against the closed handshake.
            for _ in 0..<3 {
                let seen = phases.values.count
                await client.wakeReconnect()
                try await waitForCondition { phases.values.count > seen }
            }
            XCTAssertEqual(phases.values.last, .stale)
            XCTAssertFalse(watch.isCancelled)

            fixture.server.cutHandshakes(false)
            await client.wakeReconnect()
            try await waitForCondition { phases.values.last == .current }
            XCTAssertEqual(fixture.challengeCount, 0, "A network outage does not need new credentials")
        }
    }

    func testCutHandshakeAndUnreadableReplyDuringRecoveryAreTriedAgain() async throws {
        try await withWatchingFixture { fixture, client, phases, _ in
            // Waiting for unlock proves that the recovery of the owner's access runs, not the plain stream retry.
            await client.setAccessExpiryForLockTest(.now)
            try XCTUnwrap(fixture.streams.values.last).drop()
            await client.wakeReconnect()
            try await waitForCondition { phases.values.last == .waitingForUnlock }

            fixture.server.cutHandshakes(true)
            fixture.device.permit()
            await client.wakeReconnect()
            try await waitForCondition { phases.values.last == .stale }

            fixture.garbleService(true)
            let before = fixture.server.requests.count
            fixture.server.cutHandshakes(false)
            await client.wakeReconnect()
            // The second request shows that the first unreadable reply did not end the recovery.
            try await waitForCondition { fixture.server.requests.count > before + 1 }
            XCTAssertEqual(phases.values.last, .stale)

            fixture.garbleService(false)
            await client.wakeReconnect()
            try await waitForCondition { phases.values.last == .current }
            XCTAssertEqual(fixture.service.refreshCount, 1)
        }
    }

    func testWakeDuringAFailingAttemptStartsTheNextOneAtOnce() async throws {
        try await withWatchingFixture { fixture, client, phases, _ in
            fixture.holdService(true)
            try XCTUnwrap(fixture.streams.values.last).drop()
            try await waitForCondition { fixture.heldService.values.count == 1 }
            // A refusal, because URLSession itself sends a request again after a dropped connection.
            fixture.heldService.values[0].json(503, [:])
            try await waitForCondition { fixture.heldService.values.count == 2 }
            // Without the wake, the wait after this second failure is at least 4 s.
            await client.wakeReconnect()
            fixture.heldService.values[1].json(503, [:])
            try await waitForCondition(timeout: .seconds(2)) { fixture.heldService.values.count == 3 }

            fixture.holdService(false)
            fixture.heldService.values.last?.json(503, [:])
            await client.wakeReconnect()
            try await waitForCondition { phases.values.last == .current }
        }
    }

    func testOnlyCertificateFailuresCountAsTrustFailures() {
        for code in [URLError.Code.serverCertificateUntrusted, .serverCertificateHasBadDate, .serverCertificateHasUnknownRoot,
                     .serverCertificateNotYetValid, .clientCertificateRejected] {
            XCTAssertEqual(ClientError.network(URLError(code)) as? ClientError, .trust)
        }
        for code in [URLError.Code.secureConnectionFailed, .networkConnectionLost, .timedOut, .notConnectedToInternet] {
            XCTAssertEqual(ClientError.network(URLError(code)) as? ClientError, .offline)
        }
    }

    func testRevocationIdentityChangeTrustAndEnclavePolicyStillFailClosed() async throws {
        XCTAssertEqual(EnclaveDevice.protection, kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String)
        XCTAssertEqual(EnclaveDevice.flags, [.privateKeyUsage])
        XCTAssertTrue(EnclaveDevice.noninteractive().interactionNotAllowed)

        try await assertTerminalAfterUnlock(expected: .revoked, expectedPhase: .revoked) { $0.revokeChallenge(); $0.device.permit() }
        try await assertTerminalAfterUnlock(expected: .identityChanged, expectedPhase: nil) { $0.replaceServerIdentity(); $0.device.permit() }

        let server = try LoopbackHTTPS()
        let wrongCA = try LoopbackHTTPS()
        defer { server.close(); wrongCA.close() }
        let untrusted = server.client(roots: [wrongCA.certificate], storage: MemoryVault(), device: SoftwareDevice())
        defer { Task { await untrusted.close() } }
        do {
            try await untrusted.watchWithReconnect(apply: { _, _, _ in }, status: { _ in })
            XCTFail("Expected ClientError.trust")
        } catch let error as ClientError {
            XCTAssertEqual(error, .trust)
        }
    }

}

fileprivate func assertTerminalAfterUnlock(
    expected: ClientError, expectedPhase: StreamStatus?, configure: (LockedRecoveryFixture) -> Void
) async throws {
    try await withWatchingFixture { fixture, client, phases, watch in
        await client.setAccessExpiryForLockTest(.now)
        try XCTUnwrap(fixture.streams.values.last).drop()
        await client.wakeReconnect()
        try await waitForCondition { phases.values.last == .waitingForUnlock }

        configure(fixture)
        await client.wakeReconnect()
        do {
            try await watch.value
            XCTFail("Expected \(expected)")
        } catch let error as ClientError {
            XCTAssertEqual(error, expected)
        }
        if let expectedPhase { XCTAssertEqual(phases.values.last, expectedPhase) }
    }
}

fileprivate func withWatchingFixture(
    _ body: (LockedRecoveryFixture, ChecklistClient, Record<StreamStatus>, Task<Void, Error>) async throws -> Void
) async throws {
    let fixture = try LockedRecoveryFixture()
    defer { fixture.server.close() }
    let client = try await fixture.pairedClient()
    defer { Task { await client.close() } }
    let phases = Record<StreamStatus>()
    let watch = Task { try await client.watchWithReconnect(apply: { _, _, _ in }, status: { phases.add($0) }) }
    defer { watch.cancel() }
    try await waitForCondition { phases.values.last == .current }
    try await body(fixture, client, phases, watch)
}

fileprivate func waitForCondition(timeout: Duration = .seconds(5), _ ready: @escaping @Sendable () async -> Bool) async throws {
    let deadline = ContinuousClock.now + timeout
    while ContinuousClock.now < deadline {
        if await ready() { return }
        try await Task.sleep(for: .milliseconds(15))
    }
    XCTFail("Timed out waiting for signing recovery condition")
}

fileprivate final class LockedRecoveryFixture: @unchecked Sendable {
    let server: LoopbackHTTPS
    let device = SoftwareDevice()
    let service: ScriptedService
    let streams = Record<LoopbackHTTPS.Reply>()
    let cursors = Record<String>()
    private let lock = NSLock()
    private var unauthorizedEvents = 0
    private var rejectChallenge401 = false
    private var revokedChallenge = false
    private var replacementServerID: String?
    private var garbled = false
    private var holdsService = false
    let heldService = Record<LoopbackHTTPS.Reply>()

    init() throws {
        server = try LoopbackHTTPS()
        service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        service.install(on: server) { [weak self] request, reply in
            self?.handle(request, reply: reply) ?? false
        }
    }

    var challengeCount: Int { server.requests.count { $0.path == "/v1/auth/token/challenge" } }
    func failNextEventUnauthorized() { lock.withLock { unauthorizedEvents += 1 } }
    func rejectRefreshChallengeWith401() { lock.withLock { rejectChallenge401 = true } }
    func holdService(_ on: Bool) { lock.withLock { holdsService = on } }
    func garbleService(_ on: Bool) { lock.withLock { garbled = on } }
    func revokeChallenge() { lock.withLock { revokedChallenge = true } }
    func replaceServerIdentity() { lock.withLock { replacementServerID = UUID().uuidString.lowercased() } }

    func pairedClient() async throws -> ChecklistClient {
        let client = server.client(storage: MemoryVault(), device: device)
        _ = try await client.probe()
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        device.setScreenLocked(true)
        return client
    }

    private func handleService(_ reply: LoopbackHTTPS.Reply) -> Bool {
        let (held, unreadable, replacement) = lock.withLock { (holdsService, garbled, replacementServerID) }
        if held {
            heldService.add(reply)
        } else if unreadable {
            reply.send(200, bytes: Data("<html></html>".utf8), headers: ["Content-Type": "text/html"])
        } else if let replacement {
            reply.json(["data": [
                "server_id": replacement, "incarnation": service.incarnation, "authority_epoch": 1,
                "version": "mock-5c", "capabilities": ["owner_pairing", "events"],
                "transfer_origin": server.directOrigin.description,
            ]])
        } else { return false }
        return true
    }

    private func handle(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) -> Bool {
        switch request.path {
        case "/v1/service": return handleService(reply)
        case "/v1/events":
            let refuse = lock.withLock { () -> Bool in
                guard unauthorizedEvents > 0 else { return false }
                unauthorizedEvents -= 1
                return true
            }
            if refuse { reply.json(401, ["error": ["code": "UNAUTHORIZED"]]); return true }
            streams.add(reply)
            cursors.add(request.headers["last-event-id"] ?? request.query ?? "")
            reply.stream()
            reply.write(ActivityFrame.ready("frontier"))
            return true
        case "/v1/auth/token/challenge":
            let state = lock.withLock { (revokedChallenge, rejectChallenge401) }
            if state.0 { reply.json(403, ["error": ["code": "REVOKED"]], headers: ["Cache-Control": "no-store"]); return true }
            if state.1 { reply.json(401, ["error": ["code": "UNAUTHORIZED"]], headers: ["Cache-Control": "no-store"]); return true }
            return false
        default: return false
        }
    }
}

private extension ChecklistClient {
    func setAccessExpiryForLockTest(_ instant: ContinuousClock.Instant) { accessExpiry = instant }
    func hasDeferredProactiveRefreshForLockTest() -> Bool { nextProactiveRefresh != nil && proactiveRefreshTask == nil }
}

final class EnclaveScreenLockTests: XCTestCase, @unchecked Sendable {
    func testEnclaveDeviceReportsLockedVsUnlockedKeyFailure() async throws {
        let vault = MemoryVault()
        let store = OwnerDeviceStore(files: vault)
        let origin = try ServerOrigin("https://localhost:8443")
        let uuid = UUID().uuidString.lowercased()
        let service = try JSONDecoder().decode(ServiceIdentity.self, from: Data("""
            {"server_id":"\(uuid)","incarnation":"\(uuid)","authority_epoch":"1","version":"v1","capabilities":[]}
            """.utf8))
        let installation = OwnerInstallation(origin: origin, service: service)
        let publicKey = P256.Signing.PrivateKey().publicKey.x963Representation
        try store.update(installation) { $0.key = .init(publicKey: publicKey, sealedReference: Data("broken-enclave-ref".utf8)) }

        let locked = EnclaveDevice(storage: store, screenLocked: { true })
        XCTAssertThrowsError(try locked.checkSigning(in: installation)) { XCTAssertEqual($0 as? ClientError, .signingLocked) }
        let lockedSigner = try await locked.authorizeSigning(in: installation, ownerAction: false)
        XCTAssertThrowsError(try lockedSigner(Data("probe".utf8))) { XCTAssertEqual($0 as? ClientError, .signingLocked) }

        let unlocked = EnclaveDevice(storage: store, screenLocked: { false })
        XCTAssertThrowsError(try unlocked.checkSigning(in: installation)) { XCTAssertEqual($0 as? ClientError, .signingUnavailable) }
        let unlockedSigner = try await unlocked.authorizeSigning(in: installation, ownerAction: false)
        XCTAssertThrowsError(try unlockedSigner(Data("probe".utf8))) { XCTAssertEqual($0 as? ClientError, .signingUnavailable) }
        _ = EnclaveDevice.sessionScreenLocked()
    }

    func testUnlockedSigningFailureEndsRecoveryWhileLockedWaits() async throws {
        try await assertTerminalAfterUnlock(expected: .signingUnavailable, expectedPhase: nil) { fixture in
            XCTAssertEqual(fixture.challengeCount, 0)
            fixture.device.setScreenLocked(false)
        }
    }

    func testLiveStreamCertificateSwitchOnSamePortEndsWatchWithTrustError() async throws {
        try await withWatchingFixture { fixture, client, _, watch in
            try fixture.server.useSecondIdentity(true)
            try XCTUnwrap(fixture.streams.values.last).drop()
            do { try await watch.value; XCTFail("Expected ClientError.trust") }
            catch let error as ClientError { XCTAssertEqual(error, .trust) }

            try fixture.server.useSecondIdentity(false)
            let probe = try await client.probe(); XCTAssertTrue(probe.bound)
        }
    }
}
