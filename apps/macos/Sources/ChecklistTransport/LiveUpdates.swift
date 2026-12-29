import Foundation

public enum StreamStatus: Sendable, Equatable {
    case resynchronizing, current, stale, waitingForReconciliation, waitingForUnlock, revoked, authenticationRequired
}

package struct DeliveryEventAddress: Hashable, Decodable, Sendable {
    package let project_id: OpaqueID, task_id: OpaqueID, message_id: OpaqueID, delivery_id: OpaqueID
    package let recipient_authorization_generation: OpaqueID, issue_state: String
}

public struct ResourceInvalidation: Hashable, Decodable, Sendable {
    public let id: String, projectID: String?, entityID: String?, entityKind: String?, kind: String
    public let revision: Int64?, occurredAt: String?
    package let delivery: DeliveryEventAddress?

    static let workspaceRevalidation = Self(id: "", projectID: nil, entityID: nil, entityKind: nil, kind: "reconnect", revision: nil, occurredAt: nil, delivery: nil)

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.id.opaqueID == rhs.id.opaqueID && lhs.projectID.opaqueID == rhs.projectID.opaqueID &&
            lhs.entityID.opaqueID == rhs.entityID.opaqueID && lhs.entityKind == rhs.entityKind &&
            lhs.kind == rhs.kind && lhs.revision == rhs.revision && lhs.occurredAt == rhs.occurredAt && lhs.delivery == rhs.delivery
    }
    public func hash(into hasher: inout Hasher) {
        hasher.combine(id.opaqueID); hasher.combine(projectID.opaqueID); hasher.combine(entityID.opaqueID)
        hasher.combine(entityKind); hasher.combine(kind); hasher.combine(revision); hasher.combine(occurredAt); hasher.combine(delivery)
    }
    private enum CodingKeys: String, CodingKey {
        case id = "event_id", projectID = "project_id", entityID = "entity_id", entityKind = "entity_kind", kind, revision, occurredAt = "occurred_at", delivery
    }
}

public struct WorkspaceBootstrap: Sendable { public let projection: Projection; public let cursor: String }
private struct BootstrapFields: Decodable { struct Body: Decodable { let event_cursor: String? }; let data: Body; let event_cursor: String? }
struct Coverage: Sendable { var cursor: String; var fromBootstrap = true; var applied: [OpaqueID] = []; var needsRevalidation = false }
struct SavedStreamCoverage: Sendable { let scope: InstallationScope; var coverage: Coverage }
struct OutstandingReconciliation { let task: Task<Void, Never>; var operationReturned = false; var waiter: AsyncStream<Void>.Continuation? }

extension ChecklistClient {
    public typealias Apply = @Sendable (WorkspaceBootstrap?, [ResourceInvalidation], ReconciliationGeneration) async throws -> Void

    public func watch(apply: @escaping Apply, status: @escaping @Sendable (StreamStatus) async -> Void) async throws {
        try await watch(silenceLimit: .seconds(45), apply: apply, status: status)
    }

    package func watch(
        silenceLimit: Duration, reconciliationLimit: Duration = .seconds(90),
        apply: @escaping Apply, status: @escaping @Sendable (StreamStatus) async -> Void
    ) async throws {
        guard !watching else { throw ClientError.invalidRequest }
        watching = true; defer { watching = false; live = false }
        var stamp = authorityStamp, coverage: Coverage? = restoredCoverage(), backoff = 1.0, consecutiveResets = 0
        while true {
            try await waitForReconciliation(stamp: stamp, status: status)
            let epoch = reconnectEpoch
            do {
                let active: Coverage
                if let existing = coverage { active = existing } else {
                    active = try await bootstrapCoverage(stamp: stamp, limit: reconciliationLimit, apply: apply, status: status)
                    coverage = active; storeCoverage(active)
                }
                let limits = StreamLimits(silence: silenceLimit, reconciliation: reconciliationLimit)
                let result = try await stream(from: active, stamp: stamp, limits: limits, apply: apply, status: status)
                coverage = result.coverage; storeCoverage(result.coverage)
                if result.ready { backoff = 1; consecutiveResets = 0 }
                throw result.error
            } catch ClientError.reset {
                try checkStamp(stamp); resetProjections(); stamp = authorityStamp
                coverage = nil; savedCoverage = nil; consecutiveResets += 1
                backoff = try await backoffAfterReset(consecutiveResets, backoff: backoff, status: status)
            } catch let ClientError.refused(code, _) where code == 401 || code == 403 {
                throw await handleStreamRefusal(code, coverage: coverage, status: status)
            } catch ClientError.pairingRequired {
                storeCoverage(coverage, revalidate: true); await status(binding == nil ? .authenticationRequired : .stale); throw ClientError.pairingRequired
            } catch ClientError.identityChanged { savedCoverage = nil; throw ClientError.identityChanged }
            catch ClientError.trust { throw ClientError.trust }
            catch {
                coverage?.needsRevalidation = true; storeCoverage(coverage)
                backoff = try await waitToReconnect(stamp: stamp, since: epoch, backoff: backoff, status: status)
            }
        }
    }

    private func backoffAfterReset(_ count: Int, backoff: Double, status: @Sendable (StreamStatus) async -> Void) async throws -> Double {
        guard count > 1 else { return backoff }
        await status(.resynchronizing); try await Task.sleep(for: .seconds(backoff))
        return min(30, backoff * 2)
    }

    private func bootstrapCoverage(stamp: UUID, limit: Duration, apply: @escaping Apply, status: @Sendable (StreamStatus) async -> Void) async throws -> Coverage {
        let bootstrap = try await bootstrap()
        await status(.resynchronizing)
        try await runReconciliation(limit: limit) { try await apply(bootstrap, [], $0) }
        try checkStamp(stamp)
        return Coverage(cursor: bootstrap.cursor)
    }

    private func waitToReconnect(stamp: UUID, since epoch: UInt64, backoff: Double, status: @Sendable (StreamStatus) async -> Void) async throws -> Double {
        try checkStamp(stamp); live = false; cancelTransfers(); await status(.stale)
        let retryAt = ContinuousClock.now + .seconds(min(30, backoff * Double.random(in: 1...1.25)))
        try await waitForReconciliation(stamp: stamp, status: status)
        try await sleepOrWake(until: retryAt, since: epoch)
        return reconnectEpoch == epoch ? min(30, backoff * 2) : 1
    }

    private func runReconciliation(limit: Duration, _ operation: @escaping @Sendable (ReconciliationGeneration) async throws -> Void) async throws {
        try Task.checkCancellation(); precondition(reconciliation == nil)
        let attempt = startDeadline(limit, timeoutError: .stale, operationReturned: { [self] in await reconciliationReturned() }, operation)
        reconciliation = OutstandingReconciliation(task: attempt.task)
        try await attempt.value(); await attempt.task.value; reconciliation = nil
    }

    private func reconciliationReturned() { reconciliation?.operationReturned = true; reconciliation?.waiter?.finish() }

    private func waitForReconciliation(stamp: UUID, status: @Sendable (StreamStatus) async -> Void) async throws {
        try checkStamp(stamp); guard let task = reconciliation?.task else { return }
        if reconciliation?.operationReturned == false {
            live = false
            let (exited, waiter) = AsyncStream<Void>.makeStream()
            reconciliation?.waiter = waiter; defer { reconciliation?.waiter = nil }
            await status(.waitingForReconciliation)
            var iterator = exited.makeAsyncIterator(); _ = await iterator.next()
            try checkStamp(stamp)
        }
        await task.value; reconciliation = nil; try checkStamp(stamp)
    }

    private func bootstrap() async throws -> WorkspaceBootstrap {
        try await verifyCurrentAuthority()
        let projection = try await read(.init(["v1", "workspace", "bootstrap"], reusable: false))
        let fields = try JSONDecoder().decode(BootstrapFields.self, from: projection.body)
        guard let cursor = fields.event_cursor ?? fields.data.event_cursor, cursor.isOpaqueHeader,
              fields.event_cursor == nil || fields.data.event_cursor == nil || fields.event_cursor.opaqueID == fields.data.event_cursor.opaqueID
        else { throw ClientError.invalidResponse }
        return WorkspaceBootstrap(projection: projection, cursor: cursor)
    }

    private struct StreamLimits: Sendable { let silence: Duration; let reconciliation: Duration }

    private func stream(
        from coverage: Coverage, stamp: UUID, limits: StreamLimits,
        apply: @escaping Apply, status: @escaping @Sendable (StreamStatus) async -> Void
    ) async throws -> (coverage: Coverage, error: Error, ready: Bool) {
        try await verifyCurrentAuthority()
        let query = coverage.fromBootstrap ? [URLQueryItem(name: "cursor", value: coverage.cursor)] : []
        var request = try http.request("GET", ["v1", "events"], query: query, token: token())
        request.timeoutInterval = 20 * 60; request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        if !coverage.fromBootstrap { request.setValue(coverage.cursor, forHTTPHeaderField: "Last-Event-ID") }
        let handle = try await startDeadline(limits.silence, timeoutError: .offline, discard: { $0.cancel() }) { [http, request] _ in
            try await http.openChunks(request)
        }.value()
        defer { handle.cancel() }
        if handle.response.statusCode == 409 { throw ClientError.reset }
        if handle.response.statusCode != 200 { throw ClientError.refused(status: handle.response.statusCode, code: nil) }
        guard handle.response.mimeType == "text/event-stream" else { throw ClientError.invalidResponse }
        try checkStamp(stamp)
        let batch = EventBatch(coverage: coverage, reconcile: { changes in
            try await self.runReconciliation(limit: limits.reconciliation) { try await self.reconcile(changes, stamp: stamp, generation: $0, apply: apply) }
        }, cancelReader: handle.cancel)
        let failure: Error
        do { try await readFrames(handle, batch: batch, stamp: stamp, silenceLimit: limits.silence, status: status); failure = ClientError.offline }
        catch { failure = error }
        await batch.stopWaitingForInput(); handle.cancel(); live = false; cancelTransfers()
        let mapped = await batch.inputTimedOut ? ClientError.offline : ClientError.network(failure)
        let disconnected = (mapped as? ClientError) == .offline
        if disconnected && !Task.isCancelled { await status(.stale) }
        await batch.finish(commitPending: disconnected && !Task.isCancelled)
        return (await batch.coverage, await batch.failure ?? mapped, await batch.reconciledReady)
    }

    private nonisolated func readFrames(
        _ handle: HTTPStreamHandle, batch: EventBatch, stamp: UUID, silenceLimit: Duration, status: @Sendable (StreamStatus) async -> Void
    ) async throws {
        try await withTaskCancellationHandler {
            var parser = FrameParser(), awaitingFrontier = true
            try await batch.startWaitingForInput(limit: silenceLimit)
            for try await chunk in handle.stream {
                for frame in try parser.push(chunk) {
                    try await handleFrame(frame, batch: batch, stamp: stamp, awaitingFrontier: &awaitingFrontier, status: status)
                    try await batch.startWaitingForInput(limit: silenceLimit)
                }
            }
        } onCancel: { handle.cancel() }
    }

    private nonisolated func handleFrame(
        _ frame: Frame, batch: EventBatch, stamp: UUID, awaitingFrontier: inout Bool, status: @Sendable (StreamStatus) async -> Void
    ) async throws {
        try await checkStamp(stamp); await scheduleProactiveRefreshIfNeeded(); try await batch.receive(frame)
        if awaitingFrontier && frame.type == "ready" {
            try await batch.reconcileReady(); try await markCurrent(stamp: stamp, status: status); awaitingFrontier = false
        }
    }

    private func markCurrent(stamp: UUID, status: @Sendable (StreamStatus) async -> Void) async throws {
        try checkStamp(stamp); _ = try token(); live = true; await status(.current)
    }

    private func reconcile(_ changes: [ResourceInvalidation], stamp: UUID, generation: ReconciliationGeneration, apply: Apply) async throws {
        try checkStamp(stamp); try generation.check(); invalidateProjections(for: changes)
        for change in changes where change.kind == "grant_revoked" || change.kind == "scope_revoked" {
            if let project = change.projectID { deny(project) }
        }
        try await apply(nil, changes, generation); try checkStamp(stamp)
    }
}
