import ChecklistOwner
import ChecklistTransport
import Foundation

package struct PortableBackupExport: Sendable {
    let project: String
    let export: String
    let manifest: Part
    let partCount: Int

    struct Part: Decodable, Sendable {
        let id: UUID
        let bytes: Int64?
        let digest: String

        init(id: UUID, digest: String) {
            self.id = id
            self.digest = digest
            bytes = nil
        }

        init(from decoder: any Decoder) throws {
            let fields = try decoder.container(keyedBy: PortablePartKey.self)
            id = try fields.decode(UUID.self, forKey: .id)
            bytes = try fields.decode(Int64.self, forKey: .bytes)
            let sha256 = try fields.decode([UInt8].self, forKey: .sha256)
            guard sha256.count == 32, let bytes, bytes >= 0 else { throw ClientError.invalidResponse }
            digest = sha256.map { String(format: "%02x", $0) }.joined()
        }

    }

    struct Manifest: Decodable {
        let project_id: String
        let export_id: UUID
        let format: String
        let version: Int
        let parts: [Part]

        func verify(_ export: PortableBackupExport) throws {
            guard format == "portable_export", version == 1,
                  project_id.opaqueID == export.project.opaqueID, export_id == UUID(uuidString: export.export),
                  parts.count == export.partCount, Set(parts.map(\.id)).count == parts.count,
                  !parts.contains(where: { $0.id == export.manifest.id }) else { throw ClientError.integrity }
        }
    }

    package init?(_ data: WatchValue, project: String) {
        guard let export = data["export_id"].string, UUID(uuidString: export) != nil,
              let id = data["manifest_id"].string.flatMap(UUID.init(uuidString:)),
              let digest = data["manifest_sha256"].string, digest.isBackupDigest,
              let count = data["part_count"].integer.flatMap(Int.init(exactly:)), count >= 0 else { return nil }
        self.project = project
        self.export = export
        manifest = .init(id: id, digest: digest)
        partCount = count
    }

    package func save(using client: StorageClient, to folder: URL,
                      validate: @Sendable () async throws -> Void = {}) async throws {
        let scope = try await client.client.currentScope()
        try await validate()
        let staging = folder.appending(path: ".checklist-" + UUID().uuidString, directoryHint: .isDirectory)
        let destination = folder.appending(path: "Checklist-export-" + export, directoryHint: .isDirectory)
        let manager = FileManager.default
        try manager.createDirectory(at: staging, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        do {
            let manifestFile = staging.appending(path: "manifest.json")
            try await download(manifest, using: client, scope: scope, to: manifestFile)
            let catalog = try JSONDecoder().decode(Manifest.self, from: Data(contentsOf: manifestFile))
            try catalog.verify(self)
            for part in catalog.parts {
                try await validate()
                let path = staging.appending(path: part.id.uuidString.lowercased() + ".json")
                try await download(part, using: client, scope: scope, to: path)
            }
            try Task.checkCancellation()
            guard try await client.client.currentScope() == scope else { throw ClientError.stale }
            try await validate()
            try manager.moveItem(at: staging, to: destination)
        } catch {
            try manager.removeItem(at: staging)
            throw error
        }
    }

    private func download(_ part: Part, using client: StorageClient, scope: InstallationScope, to file: URL) async throws {
        let id = part.id.uuidString.lowercased()
        let path = ["v1", "projects", project, "exports", export, "parts", id]
        let response = try await client.read(path, project: project, fields: ["manifest_sha256": manifest.digest])
        let grant = try transfer(response, part: part, scope: scope)
        guard FileManager.default.createFile(atPath: file.path, contents: nil, attributes: [.posixPermissions: 0o600]) else {
            throw ClientError.invalidRequest
        }
        let handle = try FileHandle(forWritingTo: file)
        defer { try? handle.close() }
        try await client.client.download(grant, toStagingFile: handle)
    }

    private func transfer(_ data: WatchValue, part: Part, scope: InstallationScope) throws -> TransferGrant {
        guard data["object_id"].string.flatMap(UUID.init(uuidString:)) == part.id,
              data["sha256"].string == part.digest,
              let size = data["size"].integer, size >= 0, part.bytes.map({ $0 == size }) != false,
              let text = data["url"].string, let url = URL(string: text),
              let expiry = data["expires_at"].string,
              let date = try? Date.ISO8601FormatStyle(includingFractionalSeconds: expiry.contains(".")).parse(expiry) else {
            throw ClientError.integrity
        }
        return TransferGrant(url: url, scope: scope, projectID: project,
                             payload: .init(bytes: size, sha256: part.digest, expiresAt: date),
                             headers: data["headers"].fields.compactMapValues(\.string))
    }
}

private enum PortablePartKey: String, CodingKey { case id, bytes, sha256 }
