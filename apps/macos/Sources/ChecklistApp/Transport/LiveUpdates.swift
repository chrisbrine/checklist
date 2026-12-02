import Foundation
import os

public enum StreamStatus: Sendable, Equatable {
    case resynchronizing, current, stale, waitingForReconciliation, revoked, authenticationRequired
}

public struct ResourceInvalidation: Hashable, Decodable, Sendable {
    public let id: String
    public let projectID: String?
    public let entityID: String?
    public let entityKind: String?
    public let kind: String
    public let revision: Int64?
    public let occurredAt: String?

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.id.opaqueID == rhs.id.opaqueID && lhs.projectID.opaqueID == rhs.projectID.opaqueID &&
            lhs.entityID.opaqueID == rhs.entityID.opaqueID && lhs.entityKind == rhs.entityKind &&
            lhs.kind == rhs.kind && lhs.revision == rhs.revision && lhs.occurredAt == rhs.occurredAt
    }

    public func hash(into hasher: inout Hasher) {
        hasher.combine(id.opaqueID)
        hasher.combine(projectID.opaqueID)
        hasher.combine(entityID.opaqueID)
        hasher.combine(entityKind)
        hasher.combine(kind)
        hasher.combine(revision)
        hasher.combine(occurredAt)
    }

    private enum CodingKeys: String, CodingKey {
        case id = "event_id", projectID = "project_id", entityID = "entity_id", entityKind = "entity_kind"
        case kind, revision, occurredAt = "occurred_at"
    }
}

public struct WorkspaceBootstrap: Sendable {
    public let projection: Projection
    public let cursor: String
}

private struct BootstrapFields: Decodable {
    struct Body: Decodable { let event_cursor: String? }
    let data: Body
    let event_cursor: String?
}

private struct Frame {
    let type: String
    let cursor: String?
    let data: Data
}

private struct FrameParser {
    private var line = Data()
    private var type = "message"
    private var id: String?
    private var data = Data()
    private var hasData = false
    private var hasComment = false
    private var frameBytes = 0
    private var skipLF = false
    private var first = true

    mutating func push(_ byte: UInt8) throws -> Frame? {
        if skipLF {
            skipLF = false
            if byte == 10 { return nil }
        }
        frameBytes += 1
        guard frameBytes <= 256 * 1024 else { throw ClientError.responseTooLarge }
        if byte != 10 && byte != 13 {
            line.append(byte)
            return nil
        }
        skipLF = byte == 13
        guard var text = String(data: line, encoding: .utf8) else { throw ClientError.invalidResponse }
        line.removeAll(keepingCapacity: true)
        if first {
            first = false
            if text.hasPrefix("\u{feff}") { text.removeFirst() }
        }
        if text.isEmpty {
            let frame: Frame?
            if hasData { frame = Frame(type: type, cursor: id, data: data) }
            else if hasComment { frame = Frame(type: "heartbeat", cursor: nil, data: Data()) }
            else { frame = nil }
            type = "message"
            id = nil
            data = Data()
            hasData = false
            hasComment = false
            frameBytes = 0
            return frame
        }
        let key = text.prefix { $0 != ":" }
        var value = text.dropFirst(key.count)
        if value.first == ":" { value = value.dropFirst() }
        if value.first == " " { value = value.dropFirst() }
        switch key {
        case "": hasComment = text.hasPrefix(":") || hasComment
        case "event": type = String(value)
        case "id": id = String(value)
        case "data":
            if hasData { data.append(10) }
            data.append(contentsOf: value.utf8)
            hasData = true
        default: break
        }
        return nil
    }
}

private struct Coverage: Sendable {
    var cursor: String
    var fromBootstrap = true
    var applied: [OpaqueID] = []
}

public struct ReconciliationGeneration: Sendable {
    private let pending = OSAllocatedUnfairLock(initialState: true)
    fileprivate let deadline: ContinuousClock.Instant

    init(limit: Duration) {
        deadline = ContinuousClock.now + limit
    }

    /// Commits a synchronous state update under the expiration lock. Prepare the update before calling.
    public func publish(_ update: () -> Void) throws {
        // The commit runs synchronously on the caller's executor and never crosses isolation.
        try pending.withLockUnchecked { active in
            try Task.checkCancellation()
            guard active, ContinuousClock.now < deadline else { throw ClientError.stale }
            update()
        }
    }

    fileprivate func check() throws {
        try publish {}
    }

    func finish() -> Bool {
        pending.withLock { active in
            let wasActive = active
            active = false
            return wasActive
        }
    }
}

private struct DeadlineAttempt<Value: Sendable> {
    let task: Task<Void, Never>
    let value: @Sendable () async throws -> Value
}

private func startDeadline<T: Sendable>(
    _ limit: Duration, timeoutError: ClientError,
    discard: @escaping @Sendable (T) -> Void = { _ in },
    operationReturned: (@Sendable () async -> Void)? = nil,
    _ operation: @escaping @Sendable (ReconciliationGeneration) async throws -> T
) -> DeadlineAttempt<T> {
    let generation = ReconciliationGeneration(limit: limit)
    let (results, resultWriter) = AsyncStream<Result<T, Error>>.makeStream(bufferingPolicy: .bufferingOldest(1))
    let work = Task {
        let result: Result<T, Error>
        do {
            try generation.check()
            result = .success(try await operation(generation))
        } catch { result = .failure(error) }
        let won = generation.finish()
        let onTime = ContinuousClock.now < generation.deadline
        await operationReturned?()
        if won && onTime {
            if case .terminated = resultWriter.yield(result), case .success(let value) = result { discard(value) }
        } else {
            if won { resultWriter.yield(.failure(timeoutError)) }
            if case .success(let value) = result { discard(value) }
        }
    }
    let timer = Task {
        do { try await Task.sleep(until: generation.deadline, clock: .continuous) }
        catch { return }
        if generation.finish() { resultWriter.yield(.failure(timeoutError)) }
    }
    return DeadlineAttempt(task: work) {
        defer {
            _ = generation.finish()
            work.cancel()
            timer.cancel()
            resultWriter.finish()
        }
        // The first result releases the waiter even if the work ignores cancellation.
        var iterator = results.makeAsyncIterator()
        guard let result = await iterator.next() else { throw CancellationError() }
        return try result.get()
    }
}

struct OutstandingReconciliation {
    let task: Task<Void, Never>
    var operationReturned = false
    var waiter: AsyncStream<Void>.Continuation?
}

private actor EventBatch {
    private static let pendingLimit = 256
    private(set) var coverage: Coverage
    private(set) var failure: Error?
    private(set) var inputTimedOut = false
    private var watchdog: Task<Void, Never>?
    private var frontier: String?
    private var events: [ResourceInvalidation] = []
    private var reconciling: Set<OpaqueID> = []
    private var flush: Task<Void, Never>?
    private let reconcile: @Sendable ([ResourceInvalidation]) async throws -> Void
    private let cancelReader: @Sendable () -> Void
    private var stopped = false

    init(
        coverage: Coverage, reconcile: @escaping @Sendable ([ResourceInvalidation]) async throws -> Void,
        cancelReader: @escaping @Sendable () -> Void
    ) {
        self.coverage = coverage
        self.reconcile = reconcile
        self.cancelReader = cancelReader
    }

    func startWaitingForInput(limit: Duration) throws {
        if let failure { throw failure }
        try Task.checkCancellation()
        let deadline = ContinuousClock.now + limit
        watchdog = Task {
            do { try await Task.sleep(until: deadline, clock: .continuous) }
            catch { return }
            guard !Task.isCancelled else { return }
            inputTimedOut = true
            cancelReader()
        }
    }

    func stopWaitingForInput() {
        watchdog?.cancel()
        watchdog = nil
    }

    func receive(_ frame: Frame) async throws {
        stopWaitingForInput()
        if inputTimedOut { throw ClientError.offline }
        if let failure { throw failure }
        if frame.type == "reset" {
            failure = ClientError.reset
            throw ClientError.reset
        }
        guard ["change", "ready", "checkpoint"].contains(frame.type) else { return }
        guard let cursor = frame.cursor, cursor.isOpaqueHeader else { throw ClientError.invalidResponse }
        if frame.type == "change" {
            try CanonicalJSON.validate(frame.data)
            let change = try JSONDecoder().decode(ResourceInvalidation.self, from: frame.data)
            guard change.id.isOpaqueHeader else { throw ClientError.invalidResponse }
            if coverage.applied.contains(change.id.opaqueID) || reconciling.contains(change.id.opaqueID) ||
                events.contains(where: { $0.id.opaqueID == change.id.opaqueID }) { return }
            events.append(change)
        }
        frontier = cursor
        startFlush()
        if events.count == Self.pendingLimit {
            // Pause the reader before accepting another frame. The scheduled
            // flush commits each batch only after reconciliation succeeds.
            try await reconcileFrontier()
        }
    }

    private func startFlush() {
        guard flush == nil, frontier != nil, !stopped, failure == nil else { return }
        flush = Task {
            do {
                try await Task.sleep(for: .milliseconds(200))
                try await reconcileBatch()
            } catch {
                if !stopped && failure == nil {
                    failure = error
                    cancelReader()
                }
            }
            flush = nil
            startFlush()
        }
    }

    private func reconcileBatch() async throws {
        guard let cursor = frontier, !stopped, failure == nil else { return }
        let changes = events
        frontier = nil
        events = []
        reconciling = Set(changes.map { $0.id.opaqueID })
        defer { reconciling.removeAll() }
        if !changes.isEmpty { try await reconcile(changes) }
        try Task.checkCancellation()
        guard !stopped, failure == nil else { return }
        coverage.cursor = cursor
        coverage.fromBootstrap = false
        coverage.applied.append(contentsOf: changes.map { $0.id.opaqueID })
        coverage.applied = Array(coverage.applied.suffix(512))
    }

    private func drain() async {
        while let flush { await flush.value }
    }

    func reconcileFrontier() async throws {
        await drain()
        if let failure { throw failure }
    }

    func finish(commitPending: Bool) async {
        if commitPending { await drain() }
        stopped = true
        flush?.cancel()
        await flush?.value
    }
}

extension ChecklistClient {
    public typealias Apply = @Sendable (WorkspaceBootstrap?, [ResourceInvalidation], ReconciliationGeneration) async throws -> Void

    public func watch(
        apply: @escaping Apply,
        status: @escaping @Sendable (StreamStatus) async -> Void
    ) async throws {
        try await watch(silenceLimit: .seconds(45), apply: apply, status: status)
    }

    func watch(
        silenceLimit: Duration, reconciliationLimit: Duration = .seconds(90),
        apply: @escaping Apply,
        status: @escaping @Sendable (StreamStatus) async -> Void
    ) async throws {
        guard !watching else { throw ClientError.invalidRequest }
        watching = true
        defer {
            watching = false
            live = false
        }
        var stamp = authorityStamp
        var coverage: Coverage?
        var backoff = 1.0
        var consecutiveResets = 0
        while true {
            try await waitForReconciliation(stamp: stamp, status: status)
            do {
                if coverage == nil {
                    await status(.resynchronizing)
                    let bootstrap = try await bootstrap()
                    try await runReconciliation(limit: reconciliationLimit) { generation in
                        try await apply(bootstrap, [], generation)
                    }
                    try checkStamp(stamp)
                    coverage = Coverage(cursor: bootstrap.cursor)
                }
                guard let previous = coverage else { throw ClientError.invalidResponse }
                let result = try await stream(
                    from: previous, stamp: stamp, silenceLimit: silenceLimit,
                    reconciliationLimit: reconciliationLimit, apply: apply, status: status
                )
                coverage = result.0
                if previous.cursor.opaqueID != result.0.cursor.opaqueID {
                    backoff = 1
                    consecutiveResets = 0
                }
                throw result.1
            } catch ClientError.reset {
                try checkStamp(stamp)
                resetProjections()
                stamp = authorityStamp
                coverage = nil
                consecutiveResets += 1
                if consecutiveResets > 1 {
                    await status(.resynchronizing)
                    try await Task.sleep(for: .seconds(backoff))
                    backoff = min(30, backoff * 2)
                }
                continue
            } catch let ClientError.refused(code, _) where code == 401 || code == 403 {
                noteRefusal(code, project: nil)
                await status(code == 401 ? .authenticationRequired : .revoked)
                throw code == 401 ? ClientError.pairingRequired : ClientError.revoked
            } catch ClientError.pairingRequired {
                await status(.authenticationRequired)
                throw ClientError.pairingRequired
            } catch ClientError.identityChanged {
                throw ClientError.identityChanged
            } catch ClientError.trust {
                throw ClientError.trust
            } catch {
                try checkStamp(stamp)
                live = false
                cancelTransfers()
                await status(.stale)
                let retryAt = ContinuousClock.now + .seconds(min(30, backoff * Double.random(in: 1...1.25)))
                try await waitForReconciliation(stamp: stamp, status: status)
                try await Task.sleep(until: retryAt, clock: .continuous)
                backoff = min(30, backoff * 2)
            }
        }
    }

    private func runReconciliation(
        limit: Duration, _ operation: @escaping @Sendable (ReconciliationGeneration) async throws -> Void
    ) async throws {
        try Task.checkCancellation()
        precondition(reconciliation == nil)
        let attempt = startDeadline(limit, timeoutError: .stale, operationReturned: { [self] in
            await reconciliationReturned()
        }, operation)
        reconciliation = OutstandingReconciliation(task: attempt.task)
        try await attempt.value()
        await attempt.task.value
        reconciliation = nil
    }

    private func reconciliationReturned() {
        reconciliation?.operationReturned = true
        reconciliation?.waiter?.finish()
    }

    private func waitForReconciliation(stamp: UUID, status: @Sendable (StreamStatus) async -> Void) async throws {
        try checkStamp(stamp)
        guard let task = reconciliation?.task else { return }
        if reconciliation?.operationReturned == false {
            live = false
            let (exited, waiter) = AsyncStream<Void>.makeStream()
            reconciliation?.waiter = waiter
            defer { reconciliation?.waiter = nil }
            await status(.waitingForReconciliation)
            var iterator = exited.makeAsyncIterator()
            _ = await iterator.next()
            try checkStamp(stamp)
        }
        await task.value
        reconciliation = nil
        try checkStamp(stamp)
    }

    private func bootstrap() async throws -> WorkspaceBootstrap {
        try await verifyCurrentAuthority()
        let projection = try await read(.init(["v1", "workspace", "bootstrap"], reusable: false))
        let fields = try JSONDecoder().decode(BootstrapFields.self, from: projection.body)
        guard let cursor = fields.event_cursor ?? fields.data.event_cursor, cursor.isOpaqueHeader,
              fields.event_cursor == nil || fields.data.event_cursor == nil ||
                fields.event_cursor.opaqueID == fields.data.event_cursor.opaqueID
        else { throw ClientError.invalidResponse }
        return WorkspaceBootstrap(projection: projection, cursor: cursor)
    }

    private func stream(
        from coverage: Coverage, stamp: UUID, silenceLimit: Duration, reconciliationLimit: Duration,
        apply: @escaping Apply,
        status: @escaping @Sendable (StreamStatus) async -> Void
    ) async throws -> (Coverage, Error) {
        try await verifyCurrentAuthority()
        let query = coverage.fromBootstrap ? [URLQueryItem(name: "cursor", value: coverage.cursor)] : []
        var request = try http.request("GET", ["v1", "events"], query: query, token: token())
        // The stream enforces its own silence deadline while reading. Give
        // URLSession the resource lifetime so a local pause can outlast silence.
        request.timeoutInterval = 20 * 60
        request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        if !coverage.fromBootstrap { request.setValue(coverage.cursor, forHTTPHeaderField: "Last-Event-ID") }
        let (bytes, response) = try await startDeadline(silenceLimit, timeoutError: .offline, discard: { $0.0.task.cancel() }) {
            [http, request] _ in
            try await http.open(request)
        }.value()
        defer { bytes.task.cancel() }
        if response.statusCode == 409 { throw ClientError.reset }
        if response.statusCode != 200 { throw ClientError.refused(status: response.statusCode, code: nil) }
        guard response.mimeType == "text/event-stream" else { throw ClientError.invalidResponse }
        try checkStamp(stamp)

        let batch = EventBatch(
            coverage: coverage,
            reconcile: { changes in
                try await self.runReconciliation(limit: reconciliationLimit) { generation in
                    try await self.reconcile(changes, stamp: stamp, generation: generation, apply: apply)
                }
            }, cancelReader: { bytes.task.cancel() }
        )
        let failure: Error
        do {
            try await readFrames(bytes, batch: batch, stamp: stamp, silenceLimit: silenceLimit, status: status)
            failure = ClientError.offline
        } catch { failure = error }
        await batch.stopWaitingForInput()
        bytes.task.cancel()
        live = false
        cancelTransfers()
        let mapped = await batch.inputTimedOut ? ClientError.offline : ClientError.network(failure)
        let disconnected = (mapped as? ClientError) == .offline
        if disconnected && !Task.isCancelled { await status(.stale) }
        await batch.finish(commitPending: disconnected && !Task.isCancelled)
        return (await batch.coverage, await batch.failure ?? mapped)
    }

    private nonisolated func readFrames(
        _ bytes: URLSession.AsyncBytes, batch: EventBatch, stamp: UUID, silenceLimit: Duration,
        status: @Sendable (StreamStatus) async -> Void
    ) async throws {
        try await withTaskCancellationHandler {
            var parser = FrameParser()
            var awaitingFrontier = true
            try await batch.startWaitingForInput(limit: silenceLimit)
            for try await byte in bytes {
                guard let frame = try parser.push(byte) else { continue }
                try await batch.receive(frame)
                // The server sends ready after the captured replay window,
                // even on cursor-bearing requests with no visible changes.
                if awaitingFrontier && frame.type == "ready" {
                    try await batch.reconcileFrontier()
                    try await markCurrent(stamp: stamp, status: status)
                    awaitingFrontier = false
                }
                try await batch.startWaitingForInput(limit: silenceLimit)
            }
        } onCancel: { bytes.task.cancel() }
    }

    private func markCurrent(stamp: UUID, status: @Sendable (StreamStatus) async -> Void) async throws {
        try checkStamp(stamp)
        _ = try token()
        live = true
        await status(.current)
    }

    private func reconcile(
        _ changes: [ResourceInvalidation], stamp: UUID, generation: ReconciliationGeneration, apply: Apply
    ) async throws {
        try checkStamp(stamp)
        try generation.check()
        let scopes = Set(changes.lazy.filter { $0.entityID == nil || $0.entityKind == nil }.map { $0.projectID.opaqueID })
        for project in scopes { invalidateProjections(project: project?.rawValue) }
        for change in changes where change.kind == "grant_revoked" || change.kind == "scope_revoked" {
            if let project = change.projectID { deny(project) }
        }
        // The view revalidates visible resources with read(_:), and marks its
        // hidden resources dirty. Install the cursor only after it returns.
        try await apply(nil, changes, generation)
        try checkStamp(stamp)
    }
}
