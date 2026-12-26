import ChecklistTransport
import Foundation

/// The web DTO is the only source of selectors. Never let the page turn an arbitrary
/// ID into a native lease, even if it knows a real digest from another window.
struct DisplayedFiles {
    var media = DisplayedMedia()
    var rows: [WatchValue] = []
    var attachments: [WatchValue] = []
    var icon: WatchValue = .null

    mutating func record(_ data: WatchValue, for query: ProjectionQuery) throws {
        guard data["project_id"].string.map({ $0.opaqueID == query.projectID.opaqueID }) != false,
              data["rows"].array.allSatisfy({ $0["project_id"].string.opaqueID == query.projectID.opaqueID })
        else { throw WatchIssue.denied }
        if let kind = MediaRead(Array(query.path.dropFirst(6))) {
            return try media.record(data, for: query, kind: kind)
        }
        switch query.path.last {
        case "workspace":
            if !query.arguments.contains(where: { $0.name == "cursor" }) { rows = [] }
            rows += data["rows"].array
        case "attachments": attachments = data["rows"].array
        default: icon = data["item"]["icon"]
        }
    }

    func authorize(_ key: inout AssetKey) throws -> Int64? {
        switch key.source {
        case .icon(let id):
            guard icon["object_id"].string.opaqueID == id, key.matches(icon) else { throw WatchIssue.denied }
            return nil
        case .attachment(let task, let id, let kind):
            guard let row = attachments.first(where: { $0["task_id"].string.opaqueID == task && $0["id"].string.opaqueID == id }),
                  key.matches(kind == "preview" ? row["preview"] : row) else { throw WatchIssue.denied }
            return nil
        case .media(let round, let item, let target, let reference):
            return try mediaSize(&key, round, item, target, reference)
        }
    }

    private func mediaSize(_ key: inout AssetKey, _ round: OpaqueID, _ item: OpaqueID, _ target: OpaqueID, _ reference: OpaqueID) throws -> Int64 {
        key.example = nil
        let sources: [WatchValue]
        if let current = media.find(round: round, id: item, target: target) {
            key.example = current.example
            sources = current.files
        } else {
            let row = rows.first { $0["round_id"].string.opaqueID == round && $0["id"].string.opaqueID == item &&
                $0["target_id"].string.opaqueID == target }
            sources = row?["originals"].array ?? []
        }
        guard let file = sources.first(where: { $0["reference_id"].string.opaqueID == reference }),
              key.matches(file), let size = Int64(file["size"].string ?? ""), size >= 0 else { throw WatchIssue.denied }
        return size
    }
}

@MainActor
final class DesktopFiles {
    typealias Loader = @Sendable (AssetKey, Int64?) async throws -> VerifiedAsset
    private struct Lease {
        let key: AssetKey
        let asset: VerifiedAsset
        let deadline: ContinuousClock.Instant
    }

    let reads: DesktopReads
    private let load: Loader
    private var open = true
    private var leases: [String: Lease] = [:]
    private var epoch = UUID()

    init(reads: DesktopReads, load: @escaping Loader) {
        self.reads = reads
        self.load = load
    }

    func open(_ url: URL) async throws -> String {
        let requested = try AssetKey(url, project: reads.project)
        let generation = epoch
        let (key, size) = try await reads.authorize(requested)
        guard open, generation == epoch else { throw WatchIssue.denied }
        expire()
        if let found = leases.first(where: { $0.value.key == key }) { return found.key }
        let asset = try await load(key, size)
        try Task.checkCancellation()
        guard open, generation == epoch, try await reads.authorize(requested) == (key, size),
              open, generation == epoch else { throw WatchIssue.denied }
        let handle = UUID().uuidString
        while leases.count >= 8 || leases.values.reduce(asset.bytes.count, { $0 + $1.asset.bytes.count }) > VerifiedAsset.byteLimit {
            guard let oldest = leases.min(by: { $0.value.deadline < $1.value.deadline }) else { throw WatchIssue.denied }
            release(oldest.key)
        }
        leases[handle] = .init(key: key, asset: asset, deadline: .now + .seconds(60))
        return handle
    }

    func asset(_ handle: String) throws -> VerifiedAsset {
        expire()
        guard open, let lease = leases[handle] else { throw WatchIssue.denied }
        return lease.asset
    }

    func checkedAsset(_ handle: String) async throws -> VerifiedAsset {
        guard let lease = leases[handle] else { throw WatchIssue.denied }
        let (key, size) = try await reads.authorize(lease.key)
        guard key == lease.key, size == nil || size == Int64(lease.asset.bytes.count) else { throw WatchIssue.denied }
        return try asset(handle)
    }

    func expire(at now: ContinuousClock.Instant = .now) { leases = leases.filter { $0.value.deadline > now } }
    func release(_ handle: String) { leases[handle] = nil }
    func invalidate() { epoch = UUID(); leases.removeAll() }
    func close() { open = false; invalidate() }
}
