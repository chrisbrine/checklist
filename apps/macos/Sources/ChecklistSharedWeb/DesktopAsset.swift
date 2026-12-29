import ChecklistEvidence
import ChecklistOwner
import ChecklistProjectSettings
import ChecklistTransport
import Foundation

struct AssetKey: Hashable, Sendable {
    enum Source: Hashable, Sendable {
        case media(OpaqueID, OpaqueID, OpaqueID, OpaqueID)
        case attachment(OpaqueID, OpaqueID, String)
        case icon(OpaqueID)
    }

    var example: MediaExampleAddress?
    let project: OpaqueID
    let source: Source
    let version: Int64
    let digest: String

    init(_ url: URL, project: PageProject) throws {
        self.project = project.id.opaqueID
        let prefix = "/v1/web/projects/\(project.selector)/"
        let path = url.path(percentEncoded: true)
        guard path.hasPrefix(prefix), let query = url.query(percentEncoded: true), url.fragment == nil,
              url.absoluteString == "checklist-app://localhost" + path + "?" + query,
              url.absoluteString.utf8.count < 8192 else { throw WatchIssue.denied }
        let pairs = query.split(separator: "&", omittingEmptySubsequences: false)
        guard pairs.count == 2, let version = Int64(pairs[0].dropFirst(15)), version > 0 else { throw WatchIssue.denied }
        let digest = String(pairs[1].dropFirst(7))
        guard query == "object_version=\(version)&sha256=\(digest)", EvidenceTarget.isDigest(digest) else { throw WatchIssue.denied }
        let parts = path.dropFirst(prefix.count).split(separator: "/", omittingEmptySubsequences: false).map(String.init)
        source = try Self.parse(parts)
        self.version = version
        self.digest = digest
    }

    init(row: DisplayedMedia.Item, file: WatchValue, project: OpaqueID) throws {
        guard let target = row.target, let version = Int64(file["version"].string ?? ""), version > 0,
              let digest = file["sha256"].string, EvidenceTarget.isDigest(digest) else { throw WatchIssue.denied }
        self.project = project
        source = try .media(row.round, row.id, target, file.requiredText("reference_id").opaqueID)
        self.version = version
        self.digest = digest
        example = row.example
    }

    private static func parse(_ parts: [String]) throws -> Source {
        let ids = try parts.map { try NativeProjection.object($0).opaqueID }
        switch parts.first {
        case "media" where parts.count == 5: return .media(ids[1], ids[2], ids[3], ids[4])
        case "icon" where parts.count == 2: return .icon(ids[1])
        case "tickets" where parts.count == 5 && parts[2] == "attachments":
            guard EvidenceRepresentation(rawValue: parts[4]) != nil else { throw WatchIssue.denied }
            return .attachment(ids[1], ids[3], parts[4])
        default: throw WatchIssue.denied
        }
    }

    func matches(_ metadata: WatchValue) -> Bool {
        metadata["version"].string == String(version) && metadata["sha256"].string == digest
    }
}

/// Retain the private file only while its verified view handle exists. Its URL is
/// available to AVFoundation, never to the script, a response header, or a log.
final class VerifiedAsset: Sendable {
    private enum Storage: Sendable {
        case memory(Data)
        case file(VerifiedFileDescriptor)
    }

    static let rangeLimit = 8 * 1024 * 1024
    static let byteLimit = 256 * 1024 * 1024
    private let storage: Storage
    let count: Int
    let mime: String
    let file: EvidenceFile?
    let frames: DesktopFrame.Session?

    var bytes: Data {
        switch storage {
        case .memory(let data): data
        case .file(let reader): (try? reader.mappedData()) ?? Data()
        }
    }

    init(key: AssetKey, version: Int64, expectedSize: Int64, bytes: Data, file: EvidenceFile? = nil) throws {
        guard version == key.version, expectedSize == bytes.count, bytes.count <= Self.byteLimit,
              bytes.sha256 == key.digest else { throw ClientError.integrity }
        storage = .memory(bytes)
        count = bytes.count
        self.file = file
        mime = Self.mediaType(bytes)
        frames = file.map { DesktopFrame.Session(url: $0.url) }
    }

    init(key: AssetKey, file: EvidenceFile, expectedSize: Int64?) throws {
        guard file.version == key.version, file.sha256 == key.digest else { throw ClientError.integrity }
        let reader = try VerifiedFileDescriptor(url: file.url, limit: Self.byteLimit)
        guard expectedSize == nil || expectedSize == Int64(reader.count) else { throw ClientError.integrity }
        let head = try reader.read(offset: 0, length: min(reader.count, 16))
        storage = .file(reader)
        count = reader.count
        self.file = file
        mime = Self.mediaType(head)
        frames = DesktopFrame.Session(url: file.url)
    }

    deinit {
        frames?.cancel()
        file?.discard()
    }

    func slice(_ range: Range<Int>) throws -> Data {
        guard range.lowerBound >= 0, range.upperBound <= count, range.lowerBound <= range.upperBound else { throw WatchIssue.denied }
        switch storage {
        case .memory(let data): return data[range]
        case .file(let reader): return try reader.read(offset: range.lowerBound, length: range.count)
        }
    }

    static func mediaType(_ data: Data) -> String { VerifiedFileDescriptor.mediaType(data) }

    func response(_ range: String?) -> WebBundle.Reply {
        var headers = ["Accept-Ranges": "bytes", "Content-Type": mime, "Content-Length": String(count),
                       "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff",
                       "Content-Security-Policy": "default-src 'none'; sandbox"]
        guard let range else { return .init(status: 200, headers: headers, body: bytes) }
        guard let interval = ByteRangeSpec.parse(range, total: count),
              let body = try? slice(interval.lowerBound..<(interval.upperBound + 1)) else {
            headers["Content-Length"] = "0"
            headers["Content-Range"] = "bytes */\(count)"
            return .init(status: 416, headers: headers, body: Data())
        }
        headers["Content-Range"] = "bytes \(interval.lowerBound)-\(interval.upperBound)/\(count)"
        headers["Content-Length"] = String(body.count)
        return .init(status: 206, headers: headers, body: body)
    }
}

struct NativeAssets: Sendable {
    let client: ChecklistClient
    let project: String
    let view: String

    func load(_ key: AssetKey, size: Int64?) async throws -> VerifiedAsset {
        let scope = try await client.currentProjectScope(project)
        let asset: VerifiedAsset
        if case .icon = key.source {
            asset = try await fetch(key, scope: scope, size: size)
        } else {
            asset = try await readTwice { try await fetch(key, scope: scope, size: size) } before: {
                guard try await client.currentProjectScope(project) == scope else { throw WatchIssue.changed }
            }
        }
        try Task.checkCancellation()
        guard try await client.currentProjectScope(project) == scope else { throw WatchIssue.changed }
        return asset
    }

    private func fetch(_ key: AssetKey, scope: InstallationScope, size: Int64?) async throws -> VerifiedAsset {
        try await OwnerReadNamespace.$current.withValue(view + UUID().uuidString) {
            try await acquire(key, scope: scope, size: size)
        }
    }

    private func acquire(_ key: AssetKey, scope: InstallationScope, size: Int64?) async throws -> VerifiedAsset {
        if case .icon(let object) = key.source {
            let reader = ProjectIconReader(client: client, scope: scope, project: project, generation: view)
            let data = try await reader.verifiedIcon(object: object.rawValue, version: key.version, digest: key.digest)
            return try VerifiedAsset(key: key, version: key.version, expectedSize: Int64(data.count), bytes: data)
        }
        let file: EvidenceFile
        switch key.source {
        case .icon: throw WatchIssue.denied
        case .attachment(let task, let attachment, let representation):
            file = try await readAttachment(task, attachment, representation)
        case .media:
            guard let size else { throw WatchIssue.denied }
            let target = try await resolveMedia(key, size: size)
            let cacheKey = SharedEvidenceCache.Key(client: client, scope: scope, project: project,
                                                   object: (key.version, key.digest, size, target.ext))
            file = try await SharedEvidenceCache.shared.acquire(key: cacheKey, requiresReleased: target.requiresReleased,
                                                                fetch: target.read)
        }
        do {
            guard file.sha256 == key.digest else { throw WatchIssue.changed }
            return try VerifiedAsset(key: key, file: file, expectedSize: size)
        } catch {
            file.discard()
            throw error
        }
    }

    func inspection(_ key: AssetKey, size: Int64) async throws -> EvidenceFile {
        try await resolveMedia(key, size: size).read()
    }

    private struct MediaTarget: Sendable {
        let requiresReleased: Bool
        let ext: String
        let read: @Sendable () async throws -> EvidenceFile
    }

    private func resolveMedia(_ key: AssetKey, size: Int64) async throws -> MediaTarget {
        guard case .media(let round, let id, let target, let reference) = key.source,
              (0...Int64(VerifiedAsset.byteLimit)).contains(size) else { throw WatchIssue.denied }
        let item = try await current(round, id, target)
        if let address = key.example {
            let example = try historicalOriginal(address, item: item, key: key, reference: reference, size: size)
            let ext = URL(fileURLWithPath: example.name).pathExtension
            return MediaTarget(requiresReleased: true, ext: ext) { [client] in
                let file = try await example.read(using: client)
                guard file.released else { file.discard(); throw WatchIssue.changed }
                return file
            }
        }
        let original = try original(item, reference)
        guard original.objectVersion == key.version, original.sha256 == key.digest else { throw WatchIssue.changed }
        let needsRelease: Bool = if case .attachment = original { true } else { false }
        let ext = URL(fileURLWithPath: original.name).pathExtension
        return MediaTarget(requiresReleased: needsRelease, ext: ext) { [client] in
            let file = try await original.readOriginal(using: client)
            // Managed media has a time-limited lease. Retained attachments and
            // historical examples additionally require an acknowledged hold release.
            if needsRelease, !file.released { file.discard(); throw WatchIssue.changed }
            return file
        }
    }

    private func current(_ round: OpaqueID, _ id: OpaqueID, _ target: OpaqueID) async throws -> WatchValue {
        let item = try await client.ownerQuery("media_item_get", project: project, fields: ["round_id": round.rawValue, "item_id": id.rawValue])
        guard item["project_id"].string.opaqueID == project.opaqueID, item["round_id"].string.opaqueID == round,
              item["id"].string.opaqueID == id, item["target"]["id"].string.opaqueID == target else { throw WatchIssue.changed }
        return item
    }

    private func historicalOriginal(_ address: MediaExampleAddress, item: WatchValue, key: AssetKey,
                                    reference: OpaqueID, size: Int64) throws -> MediaExampleOriginal {
        let decision = item["decision"]
        guard item["published"].bool == true, decision["disposition"].string == "accepted",
              decision["id"].string.opaqueID == address.decision.opaqueID,
              let winner = decision["winner_id"].string.opaqueID,
              let candidate = item["candidates"].array.first(where: { $0["id"].string.opaqueID == winner }),
              let slot = candidate["slots"].array.first(where: { $0["object_id"].string.opaqueID == reference }),
              let record = item["originals"].array.first(where: { $0["reference_id"].string.opaqueID == reference })
        else { throw WatchIssue.changed }
        let original = try MediaExampleOriginal(address: address, reference: reference.rawValue, slot: slot, original: record)
        guard original.version == key.version, original.digest == key.digest, original.bytes == size else { throw WatchIssue.changed }
        return original
    }

    private func original(_ item: WatchValue, _ reference: OpaqueID) throws -> MediaOriginal {
        for original in try MediaRetainedInspection.originals(for: item) {
            switch original {
            case .managed(let ref, _, _, _, _, _), .attachment(let ref, _):
                if ref == reference { return original }
            default: break
            }
        }
        throw WatchIssue.missing
    }

    private func readAttachment(_ task: OpaqueID, _ attachment: OpaqueID, _ representation: String) async throws -> EvidenceFile {
        let record = try await client.ownerQuery("attachment_read", project: project, fields: ["attachment_id": attachment.rawValue])
        guard let target = EvidenceTarget(record, ticket: WatchID(project, task.rawValue)), target.attachment.opaqueID == attachment,
              let kind = EvidenceRepresentation(rawValue: representation) else { throw WatchIssue.changed }
        return try await EvidenceReader(client: client).read(target, as: kind, maximumBytes: Int64(VerifiedAsset.byteLimit))
    }
}
