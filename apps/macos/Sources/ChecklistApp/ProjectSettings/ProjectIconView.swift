import AppKit
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct ProjectIconView: View {
    private let project: WatchValue
    private let size: CGFloat
    private let reader: ProjectIconReader?
    @Environment(\.projectIconReaders) private var readers
    @State private var loaded: LoadedProjectIcon?

    public init(project: WatchValue, size: CGFloat = 20, reader: ProjectIconReader? = nil) {
        self.project = project
        self.size = size
        self.reader = reader
    }

    public var body: some View {
        let reader = self.reader ?? project["id"].string.opaqueID.flatMap { readers[$0] }
        let key = reader.flatMap { IconReadKey(project: project, reader: $0) }
        Group {
            if let key, let loaded, loaded.key == key {
                Image(nsImage: loaded.image).resizable().scaledToFit()
                    .clipShape(.rect(cornerRadius: max(3, size * 0.2)))
            } else {
                Image(systemName: symbol)
                    .font(.system(size: size * 0.8))
                    .foregroundStyle(Color.named(project["accent"].string ?? ""))
            }
        }
        .frame(width: size, height: size)
        .opacity(project["archived"].bool == true ? 0.6 : 1)
        .accessibilityHidden(true)
        .task(id: key) {
            loaded = nil
            guard let key, let reader, let data = try? await reader.load(key), !Task.isCancelled,
                  let image = NSImage(data: data) else { return }
            loaded = LoadedProjectIcon(key: key, image: image)
        }
        .onDisappear { loaded = nil }
    }

    private var symbol: String {
        guard let symbol = project["icon"].string,
              NSImage(systemSymbolName: symbol, accessibilityDescription: nil) != nil else { return "folder" }
        return symbol
    }
}

public extension EnvironmentValues {
    @Entry var projectIconReaders: [OpaqueID: ProjectIconReader] = [:]
}

public struct ProjectIconReader: Sendable {
    let client: ChecklistClient
    let scope: InstallationScope
    let project: String
    let generation: String
    let scopeRevision: Int
    private let cache: ProjectIconCache

    public init(client: ChecklistClient, scope: InstallationScope, project: String, generation: String) {
        self.init(client: client, scope: scope, access: .init(project: project, generation: generation), cache: .init())
    }

    package init(client: ChecklistClient, scope: InstallationScope, access: ProjectIconAccess, cache: ProjectIconCache) {
        self.client = client
        self.scope = scope
        project = access.project
        generation = access.generation
        scopeRevision = access.scopeRevision
        self.cache = cache
    }

    func load(_ key: IconReadKey) async throws -> Data {
        guard key.scope == scope, key.project.opaqueID == project.opaqueID, key.generation == generation,
              key.client == ObjectIdentifier(client), key.scopeRevision == scopeRevision,
              try await client.currentProjectScope(project) == scope else { throw ClientError.stale }
        let data = try await cache.read(key, lease: { try await lease(key) }, download: fetch)
        try Task.checkCancellation()
        guard try await client.currentProjectScope(project) == scope else { throw ClientError.stale }
        return data
    }

    private func fetch(_ grant: TransferGrant) async throws -> Data {
        do { return try await client.downloadPreview(grant) }
        catch ClientError.invalidRequest where grant.expiresAt <= .now { throw ClientError.transferInterrupted }
    }

    private func lease(_ key: IconReadKey) async throws -> TransferGrant {
        let fields = ["object_id": key.object, "object_version": String(key.version), "sha256": key.digest]
        let path = ["v1", "projects", key.project, "icon", "lease"]
        let arguments = fields.sorted { $0.key < $1.key }.map(URLQueryItem.init)
        let record = try await client.read(.init(path, arguments: arguments, projectID: key.project,
                                                 scopeGeneration: generation, reusable: false)).decode(WatchValue.self)
        guard record["project_id"].string.opaqueID == key.project.opaqueID,
              record["object_id"].string.opaqueID == key.object.opaqueID,
              record["object_version"].integer == key.version, record["sha256"].string == key.digest,
              let bytes = record["size"].integer, (1...Int64(ProjectIconFile.maximumBytes)).contains(bytes)
        else { throw ClientError.integrity }
        return try transferGrant(record["transfer"], payload: .init(bytes: bytes, sha256: key.digest),
                                 project: key.project, scope: scope)
    }
}

private struct LoadedProjectIcon {
    let key: IconReadKey
    let image: NSImage
}

struct IconReadKey: Hashable {
    let project: String
    let object: String
    let version: Int64
    let digest: String
    let scope: InstallationScope
    let generation: String
    let client: ObjectIdentifier
    let scopeRevision: Int

    init?(project: WatchValue, reader: ProjectIconReader) {
        let asset = project["icon_asset"]
        guard let id = project["id"].string, !id.isEmpty, id.opaqueID == reader.project.opaqueID,
              asset["availability"].string == "available",
              let object = asset["object_id"].string, UUID(uuidString: object) != nil,
              let version = asset["object_version"].integer, version > 0,
              let digest = asset["sha256"].string, isIconDigest(digest) else { return nil }
        self.project = id
        self.object = object
        self.version = version
        self.digest = digest
        self.scope = reader.scope
        self.generation = reader.generation
        self.client = ObjectIdentifier(reader.client)
        self.scopeRevision = reader.scopeRevision
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.project.opaqueID == rhs.project.opaqueID && lhs.object.opaqueID == rhs.object.opaqueID &&
            lhs.version == rhs.version && lhs.digest == rhs.digest && lhs.scope == rhs.scope &&
            lhs.generation == rhs.generation && lhs.client == rhs.client && lhs.scopeRevision == rhs.scopeRevision
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(project.opaqueID)
        hasher.combine(object.opaqueID)
        hasher.combine(version)
        hasher.combine(digest)
        hasher.combine(scope)
        hasher.combine(generation)
        hasher.combine(client)
        hasher.combine(scopeRevision)
    }
}

extension ProjectIconReader {
    package func verifiedIcon(object: String, version: Int64, digest: String) async throws -> Data {
        let asset: WatchValue = .object(["availability": .string("available"), "object_id": .string(object),
                                         "object_version": .integer(version), "sha256": .string(digest)])
        guard let key = IconReadKey(project: .object(["id": .string(project), "icon_asset": asset]), reader: self)
        else { throw ClientError.invalidRequest }
        return try await load(key)
    }
}
