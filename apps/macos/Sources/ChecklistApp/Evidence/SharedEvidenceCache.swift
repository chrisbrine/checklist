import ChecklistTransport
import Darwin
import Foundation
import os

/// Shares verified temporary files across concurrent/overlapping readers (such as `DesktopAsset` and
/// `VerifiedThumbnail`) within the exact same authenticated client, scope, project, version, and SHA-256.
/// Temp files are reference-counted and immediately deleted when the last holder discards its lease.
package actor SharedEvidenceCache {
    package static let shared = SharedEvidenceCache()

    package struct Key: Hashable, Sendable {
        package let clientID: ObjectIdentifier
        package let scope: InstallationScope
        package let project: OpaqueID
        package let version: Int64
        package let sha256: String
        package let bytes: Int64
        package let pathExtension: String

        package init(client: ChecklistClient, scope: InstallationScope, project: String,
                     object: (version: Int64, sha256: String, bytes: Int64, ext: String)) {
            clientID = ObjectIdentifier(client)
            self.scope = scope
            self.project = project.opaqueID
            (version, sha256, bytes) = (object.version, object.sha256, object.bytes)
            pathExtension = object.ext.lowercased()
        }
    }

    private struct FlightKey: Hashable, Sendable {
        let key: Key
        let requiresReleased: Bool
    }

    private struct Active {
        let id: UUID
        let file: EvidenceFile
        var refs: Int
    }

    private final class Pending {
        let id = UUID()
        var task: Task<Void, Never>?
        var waiters: [UUID: CheckedContinuation<EvidenceFile, any Error>] = [:]
    }

    private var activeByID: [UUID: Active] = [:]
    private var currentByKey: [Key: UUID] = [:]
    private var releasedByKey: [Key: UUID] = [:]
    private var inFlight: [FlightKey: Pending] = [:]

    package func acquire(key: Key, requiresReleased: Bool = false,
                         fetch: @escaping @Sendable () async throws -> EvidenceFile) async throws -> EvidenceFile {
        try Task.checkCancellation()
        if let leased = existingLease(for: key, requiresReleased: requiresReleased) { return leased }
        let flight = FlightKey(key: key, requiresReleased: requiresReleased)
        let file = try await joinOrFetch(flight: flight, fetch: fetch)
        if requiresReleased && !file.released {
            file.discard()
            throw WatchIssue.changed
        }
        return file
    }

    private func existingLease(for key: Key, requiresReleased: Bool) -> EvidenceFile? {
        if let leased = leaseIfLive(releasedByKey[key], for: key) { return leased }
        releasedByKey[key] = nil
        guard !requiresReleased else { return nil }
        if let leased = leaseIfLive(currentByKey[key], for: key) { return leased }
        currentByKey[key] = nil
        return nil
    }

    private func leaseIfLive(_ id: UUID?, for key: Key) -> EvidenceFile? {
        guard let id, let entry = activeByID[id], FileManager.default.fileExists(atPath: entry.file.url.path) else {
            return nil
        }
        activeByID[id]?.refs += 1
        return lease(for: key, id: id, file: entry.file)
    }

    private func joinOrFetch(flight: FlightKey, fetch: @escaping @Sendable () async throws -> EvidenceFile) async throws -> EvidenceFile {
        try Task.checkCancellation()
        let waiterID = UUID()
        let pendingID = (inFlight[flight] ?? startPending(flight: flight, fetch: fetch)).id
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                registerWaiter(flight: flight, pendingID: pendingID, waiterID: waiterID, continuation: continuation)
            }
        } onCancel: {
            Task { await self.cancelWaiter(flight: flight, pendingID: pendingID, waiterID: waiterID) }
        }
    }

    private func registerWaiter(flight: FlightKey, pendingID: UUID, waiterID: UUID,
                                continuation: CheckedContinuation<EvidenceFile, any Error>) {
        guard !Task.isCancelled, let pending = inFlight[flight], pending.id == pendingID else {
            if let pending = inFlight[flight], pending.id == pendingID, pending.waiters.isEmpty {
                inFlight[flight] = nil
                pending.task?.cancel()
            }
            continuation.resume(throwing: CancellationError())
            return
        }
        pending.waiters[waiterID] = continuation
    }

    private func startPending(flight: FlightKey, fetch: @escaping @Sendable () async throws -> EvidenceFile) -> Pending {
        let pending = Pending()
        inFlight[flight] = pending
        pending.task = Task {
            let outcome: Result<EvidenceFile, any Error>
            do { outcome = .success(try await fetch()) }
            catch { outcome = .failure(error) }
            self.completePending(flight: flight, pendingID: pending.id, outcome: outcome)
        }
        return pending
    }

    private func cancelWaiter(flight: FlightKey, pendingID: UUID, waiterID: UUID) {
        guard let pending = inFlight[flight], pending.id == pendingID,
              let waiter = pending.waiters.removeValue(forKey: waiterID) else { return }
        waiter.resume(throwing: CancellationError())
        if pending.waiters.isEmpty {
            inFlight[flight] = nil
            pending.task?.cancel()
        }
    }

    private func completePending(flight: FlightKey, pendingID: UUID, outcome: Result<EvidenceFile, any Error>) {
        guard let pending = inFlight[flight], pending.id == pendingID else {
            if case .success(let file) = outcome { file.discard() }
            return
        }
        inFlight[flight] = nil
        let waiters = Array(pending.waiters.values)
        pending.waiters.removeAll()
        switch outcome {
        case .failure(let error):
            waiters.forEach { $0.resume(throwing: error) }
        case .success(let file):
            guard !waiters.isEmpty else { file.discard(); return }
            let id = UUID()
            activeByID[id] = Active(id: id, file: file, refs: waiters.count)
            currentByKey[flight.key] = id
            if file.released { releasedByKey[flight.key] = id }
            waiters.forEach { $0.resume(returning: lease(for: flight.key, id: id, file: file)) }
        }
    }

    private func lease(for key: Key, id: UUID, file: EvidenceFile) -> EvidenceFile {
        let released = OSAllocatedUnfairLock(initialState: false)
        return file.sharing {
            let first = released.withLock { done in
                guard !done else { return false }
                done = true
                return true
            }
            if first { Task { await self.release(key: key, id: id) } }
        }
    }

    private func release(key: Key, id: UUID) {
        guard var entry = activeByID[id] else { return }
        entry.refs -= 1
        if entry.refs <= 0 {
            activeByID[id] = nil
            if currentByKey[key] == id { currentByKey[key] = nil }
            if releasedByKey[key] == id { releasedByKey[key] = nil }
            entry.file.discard()
        } else {
            activeByID[id] = entry
        }
    }
}

/// Pins one regular verified file descriptor for safe `pread` range slicing and `.mappedIfSafe` whole-file reads
/// without copying up to 256 MiB into heap RAM.
package final class VerifiedFileDescriptor: @unchecked Sendable {
    package let url: URL
    package let count: Int
    private let fd: Int32

    package init(url: URL, limit: Int) throws {
        let descriptor = open(url.path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC)
        guard descriptor >= 0 else { throw ClientError.integrity }
        var info = stat()
        guard fstat(descriptor, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
              info.st_size >= 0, info.st_size <= Int64(limit) else {
            close(descriptor)
            throw ClientError.integrity
        }
        self.url = url
        fd = descriptor
        count = Int(info.st_size)
    }

    deinit { close(fd) }

    package func read(offset: Int, length: Int) throws -> Data {
        guard offset >= 0, length >= 0, offset <= count, length <= count - offset else { throw ClientError.integrity }
        if length == 0 { return Data() }
        var buffer = Data(count: length)
        let bytesRead: Int = buffer.withUnsafeMutableBytes { raw in
            guard let base = raw.baseAddress else { return -1 }
            var total = 0
            while total < length {
                let got = pread(fd, base.advanced(by: total), length - total, off_t(offset + total))
                if got > 0 { total += got; continue }
                if got < 0 && errno == EINTR { continue }
                return -1
            }
            return total
        }
        guard bytesRead == length else { throw ClientError.integrity }
        return buffer
    }

    package func mappedData() throws -> Data {
        try Data(contentsOf: url, options: .mappedIfSafe)
    }

    package static func mediaType(_ data: Data) -> String {
        if data.starts(with: [137, 80, 78, 71, 13, 10, 26, 10]) { return "image/png" }
        if data.starts(with: [255, 216, 255]) { return "image/jpeg" }
        if data.dropFirst(8).starts(with: "WEBP".utf8) { return "image/webp" }
        // The browser gateway only offers a GIF as a download. WebKit moves it by itself.
        if data.starts(with: "GIF87a".utf8) || data.starts(with: "GIF89a".utf8) { return "image/gif" }
        if data.dropFirst(4).starts(with: "ftyp".utf8) {
            return data.dropFirst(8).starts(with: "qt  ".utf8) ? "video/quicktime" : "video/mp4"
        }
        if data.starts(with: [26, 69, 223, 163]) { return "video/webm" }
        return "application/octet-stream"
    }
}

/// RFC 9110 §14.1.2 single byte-range parser with suffix (`bytes=-N`) and past-EOF clamping (`bytes=start-huge`).
package enum ByteRangeSpec {
    package static func parse(_ header: String, total count: Int) -> ClosedRange<Int>? {
        guard count > 0, let match = header.wholeMatch(of: /bytes=([0-9]*)-([0-9]*)/),
              !(match.1.isEmpty && match.2.isEmpty) else { return nil }
        if match.1.isEmpty { return suffixRange(match.2, total: count) }
        return boundedRange(match.1, match.2, total: count)
    }

    private static func suffixRange(_ text: Substring, total count: Int) -> ClosedRange<Int>? {
        let parsed = Int(text) ?? (text.contains { $0 != "0" } ? Int.max : nil)
        guard let suffix = parsed, suffix > 0 else { return nil }
        return max(0, count - suffix)...(count - 1)
    }

    private static func boundedRange(_ startText: Substring, _ endText: Substring, total count: Int) -> ClosedRange<Int>? {
        guard let start = Int(startText), start < count else { return nil }
        if endText.isEmpty { return start...(count - 1) }
        let end = Int(endText) ?? Int.max
        guard start <= end else { return nil }
        return start...min(end, count - 1)
    }
}
