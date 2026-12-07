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
        var failed = false
    }

    private var attempts: [Asset: Attempt] = [:]
    private let bytes = NSCache<NSString, NSData>()
    private let directory: URL?
    private let retryDelays: [Duration]
    private var activeDownloads = 0
    private var waitingDownloads: [CheckedContinuation<Void, Never>] = []

    package init(directory: URL? = nil) {
        self.init(directory: directory, retryDelays: [1, 2, 4, 8, 30].map { .seconds($0) })
    }

    init(directory: URL? = nil, retryDelays: [Duration]) {
        self.directory = directory
        self.retryDelays = retryDelays
        bytes.totalCostLimit = 32 * 1024 * 1024
    }

    func read(_ key: IconReadKey, lease: @escaping Loader, download: @escaping Download) async throws -> Data {
        let asset = Asset(key)
        // The reader has already checked current project scope and the catalog's exact digest.
        if let cached = cachedBytes(key.digest) { return cached }
        if let attempt = attempts[asset], !attempt.failed || key.scopeRevision <= attempt.revision {
            attempts[asset]?.revision = max(attempt.revision, key.scopeRevision)
            return try await attempt.task.value
        }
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
            attempts[asset]?.failed = true
            throw error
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
        bytes.setObject(data as NSData, forKey: digest as NSString, cost: data.count)
        return data
    }

    private func store(_ data: Data, digest: String) {
        bytes.setObject(data as NSData, forKey: digest as NSString, cost: data.count)
        guard let directory else { return }
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                 attributes: [.posixPermissions: 0o700])
        try? data.write(to: directory.appendingPathComponent(digest), options: .atomic)
    }
}
