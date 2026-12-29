import Foundation

struct Frame { let type: String; let cursor: String?; let data: Data }

struct FrameParser {
    static let maxLineBytes = 64 * 1024
    static let maxEventDataBytes = 256 * 1024

    private var line = Data(), type = "message", id: String?, data = Data()
    private var hasData = false, hasComment = false, skipLF = false, first = true

    mutating func push(_ chunk: Data) throws -> [Frame] {
        var frames: [Frame] = []
        try chunk.withUnsafeBytes { raw in
            let buffer = raw.bindMemory(to: UInt8.self); var index = 0
            while index < buffer.count { if let frame = try consumeSegment(buffer, index: &index) { frames.append(frame) } }
        }
        return frames
    }

    mutating func push(_ byte: UInt8) throws -> Frame? {
        if skipLF { skipLF = false; if byte == 10 { return nil } }
        if byte != 10 && byte != 13 {
            guard line.count < Self.maxLineBytes else { throw ClientError.responseTooLarge }
            line.append(byte); return nil
        }
        skipLF = byte == 13; return try processLine()
    }

    private mutating func consumeSegment(_ buffer: UnsafeBufferPointer<UInt8>, index: inout Int) throws -> Frame? {
        if skipLF { skipLF = false; if buffer[index] == 10 { index += 1; return nil } }
        let start = index
        while index < buffer.count && buffer[index] != 10 && buffer[index] != 13 { index += 1 }
        if index > start {
            guard line.count + (index - start) <= Self.maxLineBytes else { throw ClientError.responseTooLarge }
            line.append(contentsOf: buffer[start..<index])
        }
        guard index < buffer.count else { return nil }
        skipLF = buffer[index] == 13; index += 1; return try processLine()
    }

    private mutating func processLine() throws -> Frame? {
        guard var text = String(data: line, encoding: .utf8) else { throw ClientError.invalidResponse }
        line.removeAll(keepingCapacity: line.count <= 4096)
        if first { first = false; if text.hasPrefix("\u{feff}") { text.removeFirst() } }
        if text.isEmpty { return finishFrame() }
        try readField(text); return nil
    }

    private mutating func finishFrame() -> Frame? {
        let frame = hasData ? Frame(type: type, cursor: id, data: data) : (hasComment ? Frame(type: "heartbeat", cursor: nil, data: Data()) : nil)
        (type, id, data, hasData, hasComment) = ("message", nil, Data(), false, false)
        return frame
    }

    private mutating func readField(_ text: String) throws {
        let key = text.prefix { $0 != ":" }; var value = text.dropFirst(key.count)
        if value.first == ":" { value = value.dropFirst() }
        if value.first == " " { value = value.dropFirst() }
        switch key {
        case "": hasComment = text.hasPrefix(":") || hasComment
        case "event": type = String(value)
        case "id": id = String(value)
        case "data":
            let addition = value.utf8.count + (hasData ? 1 : 0)
            guard data.count + addition <= Self.maxEventDataBytes else { throw ClientError.responseTooLarge }
            if hasData { data.append(10) }
            data.append(contentsOf: value.utf8); hasData = true
        default: break
        }
    }
}

actor EventBatch {
    private static let pendingLimit = 256
    private(set) var coverage: Coverage
    private(set) var failure: Error?
    private(set) var inputTimedOut = false
    private(set) var reconciledReady = false
    private var watchdog: Task<Void, Never>?, frontier: String?, events: [ResourceInvalidation] = []
    private var reconciling: Set<OpaqueID> = [], flush: Task<Void, Never>?, flushDelay: Task<Void, Never>?
    private var immediateFlush = false, stopped = false
    private let reconcile: @Sendable ([ResourceInvalidation]) async throws -> Void
    private let cancelReader: @Sendable () -> Void

    init(coverage: Coverage, reconcile: @escaping @Sendable ([ResourceInvalidation]) async throws -> Void, cancelReader: @escaping @Sendable () -> Void) {
        (self.coverage, self.reconcile, self.cancelReader) = (coverage, reconcile, cancelReader)
    }

    func startWaitingForInput(limit: Duration) throws {
        if let failure { throw failure }
        try Task.checkCancellation()
        let deadline = ContinuousClock.now + limit
        watchdog = Task {
            do { try await Task.sleep(until: deadline, clock: .continuous) } catch { return }
            guard !Task.isCancelled else { return }
            inputTimedOut = true; cancelReader()
        }
    }

    func stopWaitingForInput() { watchdog?.cancel(); watchdog = nil }

    func receive(_ frame: Frame) async throws {
        stopWaitingForInput()
        if inputTimedOut { throw ClientError.offline }
        if let failure { throw failure }
        if frame.type == "reset" { failure = ClientError.reset; throw ClientError.reset }
        guard ["change", "ready", "checkpoint"].contains(frame.type) else { return }
        guard let cursor = frame.cursor, cursor.isOpaqueHeader else { throw ClientError.invalidResponse }
        if frame.type == "change" { try appendChange(from: frame.data) }
        frontier = cursor
        if frame.type == "ready" || events.count == Self.pendingLimit { wakeFlushImmediately() } else { startFlush() }
        if events.count == Self.pendingLimit { try await reconcileFrontier() }
    }

    private func appendChange(from data: Data) throws {
        try CanonicalJSON.validate(data)
        let change = try JSONDecoder().decode(ResourceInvalidation.self, from: data)
        guard change.id.isOpaqueHeader else { throw ClientError.invalidResponse }
        let id = change.id.opaqueID
        let seen = coverage.applied.contains(id) || reconciling.contains(id) || events.contains { $0.id.opaqueID == id }
        if !seen { events.append(change) }
    }

    private func wakeFlushImmediately() { immediateFlush = true; flushDelay?.cancel(); startFlush() }

    private func startFlush() {
        guard flush == nil, frontier != nil, !stopped, failure == nil else { return }
        flush = Task { await runFlushStep(); flush = nil; startFlush() }
    }

    private func runFlushStep() async {
        do {
            await waitForFlushWindowIfNeeded(); try Task.checkCancellation(); try await reconcileBatch()
        } catch {
            guard !stopped, failure == nil else { return }
            failure = error; cancelReader()
        }
    }

    private func waitForFlushWindowIfNeeded() async {
        if immediateFlush { immediateFlush = false; return }
        let delay: Task<Void, Never> = Task { _ = try? await Task.sleep(for: .milliseconds(200)) }
        flushDelay = delay; await delay.value; flushDelay = nil; immediateFlush = false
    }

    private func reconcileBatch() async throws {
        guard let cursor = frontier, !stopped, failure == nil else { return }
        let changes = events; frontier = nil; events = []
        reconciling = Set(changes.map { $0.id.opaqueID }); defer { reconciling.removeAll() }
        if !changes.isEmpty { try await reconcile(changes) }
        try Task.checkCancellation(); guard !stopped, failure == nil else { return }
        coverage.cursor = cursor; coverage.fromBootstrap = false
        coverage.applied.append(contentsOf: changes.map { $0.id.opaqueID })
        coverage.applied = Array(coverage.applied.suffix(512))
    }

    private func drain() async { while let flush { await flush.value } }
    func reconcileFrontier() async throws { await drain(); if let failure { throw failure } }
    func reconcileReady() async throws {
        wakeFlushImmediately(); try await reconcileFrontier()
        if coverage.needsRevalidation { try await reconcile([]) }
        reconciledReady = true
    }
    func finish(commitPending: Bool) async {
        if commitPending { await drain() }
        stopped = true; flushDelay?.cancel(); flush?.cancel(); await flush?.value
    }
}
