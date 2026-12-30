@testable import ChecklistTestFixtures
import CryptoKit
import Security
import XCTest
@testable import ChecklistTransport

private struct ExpiredReplayState: Sendable {
    let statuses = Record<StreamStatus>()
    let held = ReconciliationHold()
    let callbacks = Record<String>()
    let publication = Record<String>()
    let cancellationOnReturn = Record<Bool>()
}

private actor ReconciliationHold {
    private var waiting: [CheckedContinuation<Void, Never>] = []
    private var released = false

    func wait() async {
        guard !released else { return }
        await withCheckedContinuation { waiting.append($0) }
    }

    func release() {
        released = true
        for callback in waiting { callback.resume() }
        waiting.removeAll()
    }
}

extension TransportTests {
    func testUnreconciledChangeDoesNotAdvanceStreamCursor() async throws {
        try await checkUnreconciledCursor(reconciliationLimit: .seconds(90)) {
            throw ClientError.offline
        }
    }

    func testReconciliationTimeoutDoesNotAdvanceStreamCursor() async throws {
        try await checkUnreconciledCursor(reconciliationLimit: .milliseconds(100)) {
            try await Task.sleep(for: .seconds(3))
            XCTFail("Reconciliation should have been cancelled at its deadline")
        }
    }

    func testExpiredReplayWaitsBeforeReconnectingFromAppliedCursor() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let opened = Record<String>()
        let streams = Record<LoopbackHTTPS.Reply>()
        installReplayStream(service: service, on: server, opened: opened, streams: streams)
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let state = ExpiredReplayState()
        let watch = startExpiredReplayWatch(client: client, state: state)
        defer {
            watch.cancel()
            Task { await state.held.release() }
        }
        try await waitFor { !streams.values.isEmpty && state.statuses.values.contains(.current) }
        let initiallyLive = await client.live
        XCTAssertTrue(initiallyLive)
        streams.values[0].write(ActivityFrame.change("stalled", cursor: "must-not-resume", project: "p"))
        try await waitFor { state.statuses.values.contains(.stale) }
        // Allow two retries at the maximum original jitter while the callback is still suspended.
        try await Task.sleep(for: .milliseconds(4750))
        XCTAssertEqual(state.callbacks.values, ["stalled"])
        XCTAssertEqual(opened.values, ["cursor=boot"])
        XCTAssertEqual(state.statuses.values.last, .waitingForReconciliation)
        let liveWhileWaiting = await client.live
        XCTAssertFalse(liveWhileWaiting)
        await assertError(.stale) { try await client.sendOwnerCommand(intent("during-reconciliation"), verifyTarget: {}) }
        XCTAssertTrue(state.cancellationOnReturn.values.isEmpty)

        await state.held.release()
        try await waitFor { state.statuses.values.filter { $0 == .current }.count == 2 }
        let liveAfterResume = await client.live
        XCTAssertTrue(liveAfterResume)
        XCTAssertEqual(state.cancellationOnReturn.values, [true, false])
        XCTAssertEqual(state.publication.values, ["boot", "stalled"])
        XCTAssertEqual(opened.values, ["cursor=boot", "before-stall"])
    }

    private func startExpiredReplayWatch(
        client: ChecklistClient, state: ExpiredReplayState
    ) -> Task<Void, Error> {
        Task {
            try await client.watch(silenceLimit: .seconds(30), reconciliationLimit: .milliseconds(100)) {
                try await self.applyExpiredReplay(bootstrap: $0, changes: $1, generation: $2, state: state)
            } status: { phase in
                state.statuses.add(phase)
            }
        }
    }

    private func applyExpiredReplay(
        bootstrap: WorkspaceBootstrap?, changes: [ResourceInvalidation],
        generation: ReconciliationGeneration, state: ExpiredReplayState
    ) async throws {
        if bootstrap != nil { try generation.publish { state.publication.add("boot") } }
        guard let change = changes.first else { return }
        state.callbacks.add(change.id)
        defer { state.cancellationOnReturn.add(Task.isCancelled) }
        await state.held.wait()
        // A separate task can reach the publication guard even without inherited cancellation.
        await Task {
            XCTAssertFalse(Task.isCancelled)
            try? generation.publish { state.publication.add(change.id) }
        }.value
    }

    private func installReplayStream(
        service: ScriptedService, on server: LoopbackHTTPS, opened: Record<String>, streams: Record<LoopbackHTTPS.Reply>
    ) {
        service.install(on: server) { request, reply in
            guard request.path == "/v1/events" else { return false }
            let attempt = opened.add(request.headers["last-event-id"] ?? request.query ?? "")
            reply.stream()
            if attempt == 1 {
                reply.write(ActivityFrame.ready("before-stall"))
                streams.add(reply)
            } else {
                reply.write(ActivityFrame.change("stalled", cursor: "replayed", project: "p") + ActivityFrame.ready("replayed"))
            }
            return true
        }
    }

    func testExpiredBootstrapKeepsOneCallbackAcrossWatchRestarts() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let requests = Record<String>()
        service.install(on: server) { request, _ in
            if ["/v1/workspace/bootstrap", "/v1/events"].contains(request.path) { requests.add(request.path) }
            return false
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let held = ReconciliationHold()
        let bootstraps = Record<String>()
        let statuses = Record<StreamStatus>()
        let departures = Record<Bool>()
        func startWatch() -> Task<Void, Error> {
            Task {
                defer { departures.add(true) }
                try await client.watch(silenceLimit: .seconds(30), reconciliationLimit: .milliseconds(100)) {
                    bootstrap, _, _ in
                    guard let bootstrap else { return }
                    bootstraps.add(bootstrap.cursor)
                    await held.wait()
                } status: { statuses.add($0) }
            }
        }
        var watch = startWatch()
        defer {
            watch.cancel()
            Task { await held.release() }
        }
        for restart in 1...3 {
            try await waitFor { statuses.values.filter { $0 == .waitingForReconciliation }.count == restart }
            watch.cancel()
            try await waitFor { departures.values.count == restart }
            watch = startWatch()
        }
        try await waitFor { statuses.values.filter { $0 == .waitingForReconciliation }.count == 4 }
        XCTAssertEqual(bootstraps.values, ["boot"])
        XCTAssertEqual(requests.values, ["/v1/workspace/bootstrap"])
        let liveWhileWaiting = await client.live
        XCTAssertFalse(liveWhileWaiting)

        await held.release()
        try await waitFor { statuses.values.last == .current }
        XCTAssertEqual(bootstraps.values, ["boot", "boot"])
        XCTAssertEqual(requests.values, ["/v1/workspace/bootstrap", "/v1/workspace/bootstrap", "/v1/events"])
    }

    func testReconciliationPublicationAndExpirationHaveOneOrder() throws {
        let generation = ReconciliationGeneration(limit: .seconds(10))
        let attempted = DispatchSemaphore(value: 0)
        let expired = DispatchSemaphore(value: 0)
        let order = Record<String>()
        var expiryWonBeforeCommit = false
        try generation.publish {
            // This hook runs at the old check-to-commit gap, just before the state update.
            DispatchQueue.global().async {
                attempted.signal()
                _ = generation.finish()
                order.add("expired")
                expired.signal()
            }
            XCTAssertEqual(attempted.wait(timeout: .now() + .seconds(2)), .success)
            expiryWonBeforeCommit = expired.wait(timeout: .now() + .milliseconds(250)) == .success
            order.add("committed")
        }
        if !expiryWonBeforeCommit {
            XCTAssertEqual(expired.wait(timeout: .now() + .seconds(2)), .success)
        }
        XCTAssertEqual(order.values, ["committed", "expired"])
        XCTAssertThrowsError(try generation.publish { order.add("late commit") }) {
            XCTAssertEqual($0 as? ClientError, .stale)
        }
        XCTAssertEqual(order.values, ["committed", "expired"])
    }
}

extension TransportTests {
    private func checkUnreconciledCursor(
        reconciliationLimit: Duration, reconcile: @escaping @Sendable () async throws -> Void
    ) async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let opened = Record<String>()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/events" else { return false }
            if opened.add(request.headers["last-event-id"] ?? request.query ?? "") == 1 {
                reply.stream()
                reply.write(ActivityFrame.change("unapplied", cursor: "must-not-resume", project: "p"))
            } else {
                reply.json(401, ["error": ["code": "UNAUTHENTICATED"]])
            }
            return true
        }
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let statuses = Record<StreamStatus>()
        let callbacks = Record<String>()
        let thrown: (any Error)?
        do {
            try await client.watch(silenceLimit: .seconds(2), reconciliationLimit: reconciliationLimit) { _, changes, _ in
                guard !changes.isEmpty else { return }
                for change in changes { callbacks.add(change.id) }
                try await reconcile()
            } status: { _ = statuses.add($0) }
            thrown = nil
        } catch {
            thrown = error
        }
        let phases = statuses.values
        let diagnostic = "Watch error: \(String(reflecting: thrown)). Last phase: \(String(describing: phases.last))."
        XCTAssertEqual(thrown as? ClientError, .pairingRequired, diagnostic)
        XCTAssertEqual(callbacks.values, ["unapplied"], diagnostic)
        XCTAssertEqual(opened.values, ["cursor=boot", "cursor=boot"], diagnostic)
        XCTAssertTrue(phases.contains(.stale), diagnostic)
        XCTAssertEqual(phases.last, .authenticationRequired, diagnostic)
        await client.close()
    }

    func testNullEntityReplayInvalidatesOwnerAndProjectScopesBeforeReady() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let queries = [
            ProjectionQuery(["v1", "backups"]),
            ProjectionQuery(["v1", "projects", "p", "tickets"], projectID: "p", scopeGeneration: "1"),
            ProjectionQuery(["v1", "projects", "other", "tickets"], projectID: "other", scopeGeneration: "1"),
        ]
        let conditionalReads = Record<Bool>()
        let opened = Record<Bool>()
        installNullEntityFixture(service: service, on: server, queries: queries,
                                 conditionalReads: conditionalReads, opened: opened)
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        for query in queries { _ = try await client.read(query) }
        let applied = Record<ResourceInvalidation>()
        let atReady = Record<[ResourceInvalidation]>()
        let statuses = Record<StreamStatus>()
        let watch = Task {
            try await client.watch { _, changes, _ in
                guard !changes.isEmpty else { return }
                for query in queries { _ = try await client.read(query) }
                for change in changes { _ = applied.add(change) }
            } status: { phase in
                _ = statuses.add(phase)
                if phase == .current { _ = atReady.add(applied.values) }
            }
        }
        defer { watch.cancel() }

        try await waitFor { !atReady.values.isEmpty || statuses.values.contains(.stale) }
        try checkNullEntityReplay(atReady)
        XCTAssertEqual(conditionalReads.values, [false, false, false, false, false, true])
        XCTAssertEqual(statuses.values, [.resynchronizing, .current])
        XCTAssertEqual(opened.values.count, 1)
        await client.close()
    }

    private func installNullEntityFixture(
        service: ScriptedService, on server: LoopbackHTTPS, queries: [ProjectionQuery],
        conditionalReads: Record<Bool>, opened: Record<Bool>
    ) {
        let tag = "\"1-\(String(repeating: "a", count: 64))\""
        service.install(on: server) { request, reply in
            if queries.contains(where: { "/" + $0.path.joined(separator: "/") == request.path }) {
                let conditional = request.headers["if-none-match"] == tag
                _ = conditionalReads.add(conditional)
                if conditional { reply.send(304, headers: ["ETag": tag]) }
                else { reply.json(["data": [:]], headers: ["ETag": tag]) }
                return true
            }
            guard request.path == "/v1/events" else { return false }
            if opened.add(true) == 1 {
                reply.stream()
                reply.write(Self.nullEntityReplay())
            } else {
                reply.json(401, ["error": ["code": "UNAUTHENTICATED"]])
            }
            return true
        }
    }

    private static func nullEntityReplay() -> String {
        ActivityFrame.change("backup", cursor: "backup-cursor", project: nil, entity: nil, kind: "backup_created") +
        ActivityFrame.change("project", cursor: "project-cursor", project: "p",
                             kind: "backup_created", occurredAt: nil) +
        ActivityFrame.checkpoint("frontier") + ActivityFrame.ready("frontier")
    }

    private func checkNullEntityReplay(_ atReady: Record<[ResourceInvalidation]>) throws {
        let changes = try XCTUnwrap(atReady.values.first)
        XCTAssertEqual(changes.map(\.id), ["backup", "project"])
        XCTAssertEqual(changes.map(\.projectID), [nil, "p"])
        XCTAssertTrue(changes.allSatisfy { $0.entityID == nil && $0.entityKind == nil && $0.revision == nil })
        XCTAssertEqual(changes.map(\.occurredAt), ["2026-12-02T17:00:00.000001+00:00", nil])
    }

    func testFastReplayReconcilesAllChangesBeforeReady() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let cursors = Record<String>()
        let ids = (1...300).map { "change-\($0)" }
        let pages = ids.map { ActivityFrame.change($0, cursor: "cursor-\($0)", project: "p") }.joined()
            + ActivityFrame.ready("cursor-change-300")
        service.install(on: server) { request, reply in
            guard request.path == "/v1/events" else { return false }
            let attempt = cursors.add(request.headers["last-event-id"] ?? request.query ?? "")
            if attempt == 1 {
                reply.stream()
                // Send both replay pages and ready in the same write.
                reply.write(pages)
            } else {
                reply.json(401, ["error": ["code": "UNAUTHENTICATED"]])
            }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let batches = Record<[String]>()
        let atReady = Record<[String]>()
        let statuses = Record<StreamStatus>()
        let watch = Task {
            try await client.watch(silenceLimit: .seconds(1)) { _, changes, _ in
                guard !changes.isEmpty else { return }
                if batches.add(changes.map(\.id)) == 1 {
                    try await Task.sleep(for: .milliseconds(1_300))
                }
            } status: { phase in
                _ = statuses.add(phase)
                if phase == .current { _ = atReady.add(Array(batches.values.joined())) }
            }
        }
        defer { watch.cancel() }

        try await waitFor { !atReady.values.isEmpty || statuses.values.contains(.stale) }
        XCTAssertEqual(batches.values.first?.count, 256)
        XCTAssertEqual(try XCTUnwrap(atReady.values.first), ids)
        XCTAssertTrue(batches.values.allSatisfy { $0.count <= 256 })
        XCTAssertEqual(statuses.values, [.resynchronizing, .current])
        let live = await client.live
        XCTAssertTrue(live)
        XCTAssertEqual(cursors.values, ["cursor=boot"])
        try await waitFor { statuses.values.contains(.stale) }
        await client.close()
    }
}
