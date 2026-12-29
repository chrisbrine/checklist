import ChecklistTransport
import Foundation

package struct ProjectIconAccess: Hashable, Sendable {
    let project: String
    let generation: String
    let scopeRevision: Int

    package init(project: String, generation: String, scopeRevision: Int = 0) {
        self.project = project
        self.generation = generation
        self.scopeRevision = scopeRevision
    }
}

package actor ProjectIconCache {
    private struct Asset: Hashable {
        let scope: InstallationScope
        let client: ObjectIdentifier
        let generation: String
        let project: OpaqueID
        let object: OpaqueID
        let version: Int64
        let digest: String

        init(_ key: IconReadKey) {
            scope = key.scope
            client = key.client
            generation = key.generation
            project = key.project.opaqueID
            object = key.object.opaqueID
            version = key.version
            digest = key.digest
        }
    }

    typealias Loader = @Sendable () async throws -> TransferGrant
    typealias Download = @Sendable (TransferGrant) async throws -> Data

    private struct Attempt {
        var revision: Int
        let task: Task<Data, Error>
        var failedAt: ContinuousClock.Instant?
    }

    private var attempts: [Asset: Attempt] = [:]
    private let bytes = NSCache<NSString, NSData>()
    private let directory: URL?
    private let retryDelays: [Duration]
    private let maxFailedAttempts: Int
    private let failedTTL: Duration
    private let maxDiskBytes: Int
    private let maxDiskFiles: Int
    private var activeDownloads = 0
    private var waitingDownloads: [CheckedContinuation<Void, Never>] = []
    private nonisolated(unsafe) var closeObserver: NSObjectProtocol?

    package init(directory: URL? = nil) {
        self.init(directory: directory, retryDelays: [1, 2, 4, 8, 30].map { .seconds($0) })
    }

    init(
        directory: URL? = nil,
        retryDelays: [Duration],
        maxFailedAttempts: Int = 64,
        failedTTL: Duration = .seconds(300),
        diskLimits: (bytes: Int, files: Int) = (64 * 1024 * 1024, 256)
    ) {
        self.directory = directory
        self.retryDelays = retryDelays
        self.maxFailedAttempts = maxFailedAttempts
        self.failedTTL = failedTTL
        self.maxDiskBytes = diskLimits.bytes
        self.maxDiskFiles = diskLimits.files
        bytes.totalCostLimit = 32 * 1024 * 1024
        closeObserver = NotificationCenter.default.addObserver(
            forName: ChecklistClient.didClose, object: nil, queue: nil
        ) { [weak self] notice in
            guard let client = notice.object as? ChecklistClient else { return }
            let id = ObjectIdentifier(client)
            Task { await self?.evictClient(id) }
        }
    }

    deinit {
        if let closeObserver { NotificationCenter.default.removeObserver(closeObserver) }
    }

    var attemptCount: Int { attempts.count }

    func evictClient(_ clientID: ObjectIdentifier) {
        for (asset, attempt) in attempts where asset.client == clientID {
            if attempt.failedAt != nil { attempts[asset] = nil }
        }
    }

    func read(_ key: IconReadKey, lease: @escaping Loader, download: @escaping Download) async throws -> Data {
        pruneFailedAttempts()
        let asset = Asset(key)
        // The reader has already checked current project scope and the catalog's exact digest.
        if let cached = cachedBytes(key.digest) { return cached }
        if let attempt = attempts[asset], attempt.failedAt == nil || key.scopeRevision <= attempt.revision {
            attempts[asset]?.revision = max(attempt.revision, key.scopeRevision)
            return try await attempt.task.value
        }
        // Evict stale failed attempts for this project/object at older revisions before retrying.
        evictStaleFailures(for: asset, revision: key.scopeRevision)
        // The shared attempt can finish for sibling views when one view disappears.
        let task = Task { try await load(asset, lease: lease, download: download) }
        attempts[asset] = Attempt(revision: key.scopeRevision, task: task)
        return try await task.value
    }

    private func load(_ asset: Asset, lease: Loader, download: Download) async throws -> Data {
        do {
            let data = try await retry(lease: lease, download: download)
            store(data, digest: asset.digest)
            attempts[asset] = nil
            return data
        } catch {
            attempts[asset]?.failedAt = .now
            pruneFailedAttempts()
            throw error
        }
    }

    private func evictStaleFailures(for asset: Asset, revision: Int) {
        for (key, value) in attempts where value.failedAt != nil && key.project == asset.project && value.revision < revision {
            attempts[key] = nil
        }
    }

    private func pruneFailedAttempts() {
        let now = ContinuousClock.now
        var failed: [(Asset, ContinuousClock.Instant)] = []
        for (asset, attempt) in attempts {
            guard let failedAt = attempt.failedAt else { continue }
            if now - failedAt >= failedTTL {
                attempts[asset] = nil
            } else {
                failed.append((asset, failedAt))
            }
        }
        guard failed.count > maxFailedAttempts else { return }
        failed.sort { $0.1 < $1.1 }
        for (asset, _) in failed.prefix(failed.count - maxFailedAttempts) {
            attempts[asset] = nil
        }
    }

    private func retry(lease: Loader, download: Download) async throws -> Data {
        for delay in retryDelays {
            do { return try await acquireAndDownload(lease: lease, download: download, retrying: true) }
            catch where Self.shouldRetry(error) { try await Task.sleep(for: delay) }
        }
        return try await acquireAndDownload(lease: lease, download: download, retrying: false)
    }

    private static func shouldRetry(_ error: Error) -> Bool {
        if error is CancellationError { return true }
        switch error as? ClientError {
        case .stale, .offline, .transferInterrupted: return true
        case let .refused(status, _): return [404, 408, 429].contains(status) || (500...599).contains(status)
        default: return false
        }
    }

    private func acquireAndDownload(lease: Loader, download: Download, retrying: Bool) async throws -> Data {
        // Match the shared transport's two slots. Take a slot before requesting a short-lived lease.
        if activeDownloads < 2 {
            activeDownloads += 1
        } else {
            await withCheckedContinuation { waitingDownloads.append($0) }
        }
        defer {
            if waitingDownloads.isEmpty { activeDownloads -= 1 }
            else { waitingDownloads.removeFirst().resume() }
        }
        let grant = try await lease()
        do { return try await download(grant) }
        // Object HTTP errors such as 503 may surface as integrity failures in the shared transport.
        catch ClientError.integrity where retrying { throw ClientError.transferInterrupted }
    }

    private func cachedBytes(_ digest: String) -> Data? {
        if let cached = bytes.object(forKey: digest as NSString) { return cached as Data }
        guard let file = directory?.appendingPathComponent(digest),
              let resource = try? file.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey]),
              resource.isRegularFile == true, resource.isSymbolicLink != true,
              let handle = try? FileHandle(forReadingFrom: file) else { return nil }
        defer { try? handle.close() }
        guard let data = try? handle.read(upToCount: ProjectIconFile.maximumBytes + 1),
              (1...ProjectIconFile.maximumBytes).contains(data.count), data.ownerDigest == digest else { return nil }
        try? FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: file.path)
        bytes.setObject(data as NSData, forKey: digest as NSString, cost: data.count)
        return data
    }

    private func store(_ data: Data, digest: String) {
        bytes.setObject(data as NSData, forKey: digest as NSString, cost: data.count)
        guard let directory else { return }
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                 attributes: [.posixPermissions: 0o700])
        try? data.write(to: directory.appendingPathComponent(digest), options: .atomic)
        trimDiskCache(in: directory, preserving: digest)
    }

    private func trimDiskCache(in directory: URL, preserving current: String) {
        let keys: [URLResourceKey] = [.isRegularFileKey, .fileSizeKey, .contentModificationDateKey]
        guard let urls = try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: keys) else {
            return
        }
        var entries: [(url: URL, size: Int, modified: Date)] = []
        var totalBytes = 0
        for url in urls {
            guard let values = try? url.resourceValues(forKeys: Set(keys)), values.isRegularFile == true else { continue }
            let size = values.fileSize ?? 0
            totalBytes += size
            entries.append((url, size, values.contentModificationDate ?? .distantPast))
        }
        guard entries.count > maxDiskFiles || totalBytes > maxDiskBytes else { return }
        entries.sort { $0.modified < $1.modified }
        var remainingFiles = entries.count
        for entry in entries where entry.url.lastPathComponent != current {
            guard remainingFiles > maxDiskFiles || totalBytes > maxDiskBytes else { break }
            if (try? FileManager.default.removeItem(at: entry.url)) != nil {
                remainingFiles -= 1
                totalBytes -= entry.size
            }
        }
    }
}
