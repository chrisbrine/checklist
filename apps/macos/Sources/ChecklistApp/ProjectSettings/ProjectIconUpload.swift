import ChecklistOwner
import ChecklistTransport
import Foundation
import ImageIO
import UniformTypeIdentifiers

enum ProjectImageError: Error {
    case invalidFile

    var message: String {
        "Choose a still PNG, JPEG or WebP of at most 5 MiB and 2,048 pixels per edge."
    }
}

package struct ProjectIconFile: Sendable {
    static let maximumBytes = 5 * 1024 * 1024
    package let name: String
    let data: Data
    let digest: String

    package init(_ url: URL) throws {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let resource = try url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey])
        guard url.isFileURL, resource.isRegularFile == true, resource.isSymbolicLink != true,
              let size = resource.fileSize, (1...Self.maximumBytes).contains(size)
        else { throw ProjectImageError.invalidFile }
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        guard let bytes = try handle.read(upToCount: Self.maximumBytes + 1), bytes.count == size,
              try handle.read(upToCount: 1)?.isEmpty != false else { throw ProjectImageError.invalidFile }
        try Self.validate(bytes)
        name = url.lastPathComponent
        data = bytes
        digest = bytes.ownerDigest
    }

    static func validate(_ bytes: Data) throws {
        let options = [kCGImageSourceShouldCache: false] as CFDictionary
        guard (1...maximumBytes).contains(bytes.count), !isAnimatedWebP(bytes),
              let source = CGImageSourceCreateWithData(bytes as CFData, options),
              let type = CGImageSourceGetType(source) as String?,
              [UTType.png.identifier, UTType.jpeg.identifier, UTType.webP.identifier].contains(type),
              CGImageSourceGetCount(source) == 1,
              let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, options) as? [CFString: Any],
              let width = properties[kCGImagePropertyPixelWidth] as? Int, (1...2_048).contains(width),
              let height = properties[kCGImagePropertyPixelHeight] as? Int, (1...2_048).contains(height),
              CGImageSourceCreateImageAtIndex(source, 0, options) != nil,
              CGImageSourceGetStatusAtIndex(source, 0) == .statusComplete
        else { throw ProjectImageError.invalidFile }
    }

    private static func isAnimatedWebP(_ bytes: Data) -> Bool {
        let header = Array(bytes.prefix(21))
        return header.count == 21 && header[8..<16].elementsEqual("WEBPVP8X".utf8) && header[20] & 2 != 0
    }

    func upload(_ grant: TransferGrant, over channel: ProjectSettingsClient) async throws {
        let temporary = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try data.write(to: temporary, options: [.withoutOverwriting])
        defer { try? FileManager.default.removeItem(at: temporary) }
        try await channel.authorize()
        try await channel.client.upload(temporary, with: grant)
    }
}

package struct ProjectIconUpload: Sendable {
    let file: ProjectIconFile
    let basis: ProjectRevision

    package init(file: ProjectIconFile, basis: ProjectRevision) { self.file = file; self.basis = basis }

    private var base: [String] { ["v1", "projects", basis.project, "uploads"] }

    package func start(over channel: ProjectSettingsClient) async throws -> ProjectStep {
        let bytes = Int64(file.data.count)
        let reserve = ProjectCommand(method: "upload_reserve", project: basis.project,
                                     subject: basis.project + ":" + file.digest,
                                     fields: ["kind": .string("project_icon"), "size": .integer(bytes),
                                              "sha256": .string(file.digest), "name": .string(file.name)],
                                     basis: basis, route: base)
        return try await ProjectStep.follow(channel.send(reserve), over: channel, project: basis.project) { upload, channel in
            try await put(upload, over: channel)
        }
    }

    private func put(_ upload: WatchValue, over channel: ProjectSettingsClient) async throws -> ProjectStep {
        let reservation = try IconReservation(upload)
        guard upload["state"].string == "reserved", upload["size"].integer == Int64(file.data.count),
              upload["sha256"].string == file.digest else { throw ClientError.integrity }
        let grant = try transferGrant(upload["transfer"], payload: .init(bytes: Int64(file.data.count), sha256: file.digest),
                                      project: basis.project, scope: channel.scope)
        try await channel.verify(basis)
        try await file.upload(grant, over: channel)
        return try await commit(reservation, over: channel)
    }

    private func commit(_ reservation: IconReservation, over channel: ProjectSettingsClient) async throws -> ProjectStep {
        let id = reservation.uploadID
        let command = ProjectCommand(method: "upload_commit", project: basis.project, subject: id,
                                     fields: ["upload_id": .string(id)], basis: basis, route: base + [id, "commit"])
        return try await ProjectStep.follow(channel.send(command), over: channel, project: basis.project) { object, channel in
            guard try IconReservation(object) == reservation, object["state"].string == "published",
                  object["sha256"].string.map(isIconDigest) == true,
                  let bytes = object["size"].integer, bytes > 0
            else { throw ClientError.integrity }
            return try await ProjectStep.send(.bound("project_icon_import", basis, ["staged_upload": .string(id)]),
                                              through: channel)
        }
    }
}

private struct IconReservation: Equatable {
    let uploadID: String
    let objectID: String
    let version: Int64

    init(_ row: WatchValue) throws {
        uploadID = try row.requiredText("upload_id")
        objectID = try row.requiredText("object_id")
        version = try row.requiredRevision("object_version")
        guard UUID(uuidString: uploadID) != nil, UUID(uuidString: objectID) != nil else {
            throw ClientError.invalidResponse
        }
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.uploadID.opaqueID == rhs.uploadID.opaqueID && lhs.objectID.opaqueID == rhs.objectID.opaqueID &&
            lhs.version == rhs.version
    }
}

func transferGrant(
    _ transfer: WatchValue, payload: TransferGrant.Payload, project: String, scope: InstallationScope
) throws -> TransferGrant {
    let expires = try transfer.requiredText("expires_at")
    let date = ISO8601DateFormatter()
    date.formatOptions.insert(.withFractionalSeconds)
    let headers = transfer["headers"].fields.compactMapValues(\.string)
    guard let url = transfer["url"].string.flatMap(URL.init(string:)),
          let expiry = date.date(from: expires) ?? ISO8601DateFormatter().date(from: expires),
          headers.count == transfer["headers"].fields.count else { throw ClientError.invalidResponse }
    return .init(url: url, scope: scope, projectID: project, payload: payload, expiresAt: expiry, headers: headers)
}

func isIconDigest(_ digest: String) -> Bool {
    digest.utf8.count == 64 && digest.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
}
