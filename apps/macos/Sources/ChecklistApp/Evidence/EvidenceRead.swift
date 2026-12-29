import ChecklistTransport
import Foundation

public enum EvidenceRepresentation: String, CaseIterable, Sendable { case preview, original }

public struct EvidenceTarget: Hashable, Sendable {
    public let ticket: WatchID
    private let attachmentID: OpaqueID
    package var attachment: String { attachmentID.rawValue }
    package let revision: Int64?
    package let objectVersion: Int64?
    package let sha256: String?
    let previewSHA256: String?
    public let name: String
    let source: String?
    let availability: String?
    let mode: String?
    package let retained: RetainedAttachment?
    package var isRetained: Bool { retained != nil }

    public init?(_ value: WatchValue, ticket: WatchID, reference: Bool = false) {
        self.init(value, ticket: ticket, reference: reference, previous: false)
    }
    package init?(_ value: WatchValue, ticket: WatchID, reference: Bool, previous: Bool) {
        guard let attachment = value.text("attachment_id", "artifact_id") ?? (reference ? nil : value["id"].string),
              value["project_id"].string.map({ $0.opaqueID == ticket.project.opaqueID }) != false,
              value["task_id"].string.map({ $0.opaqueID == ticket.id.opaqueID }) != false else { return nil }
        let digest = value.text("sha256", "artifact_sha256", "digest")
        let revision = (reference ? value["attachment_revision"] : value["revision"]).integer
        guard reference ? Self.isDigest(digest) : revision != nil else { return nil }
        self.ticket = ticket
        attachmentID = attachment.opaqueID
        self.revision = revision
        objectVersion = value["object_version"].integer
        sha256 = digest
        previewSHA256 = value["preview_sha256"].string
        name = value.text("name", "filename", "label") ?? attachment
        source = value.text("source_machine", "source", "author", "origin")
        availability = value["availability"].string
        mode = value["mode"].string
        if previous {
            guard let digest, Self.isDigest(digest), let objectVersion, objectVersion > 0,
                  let revision, revision > 0, let size = value["size"].integer, size >= 0,
                  availability == "available", mode == "managed",
                  value["project_id"].string.opaqueID == ticket.project.opaqueID,
                  value["task_id"].string.opaqueID == ticket.id.opaqueID else { return nil }
            retained = .init(attachment.opaqueID, in: (ticket.project.opaqueID, ticket.id.opaqueID), name: name, object: (objectVersion, size, digest))
        } else { retained = nil }
    }

    public var metadata: WatchValue {
        .object([
            "name": .string(name), "source": source.map(WatchValue.string) ?? .null,
            "revision": revision.map(WatchValue.integer) ?? .null,
            "object_version": objectVersion.map(WatchValue.integer) ?? .null,
            "sha256": sha256.map(WatchValue.string) ?? .null,
            "availability": availability.map(WatchValue.string) ?? .null,
        ])
    }

    package static func isDigest(_ value: String?) -> Bool {
        guard let value, value.utf8.count == 64 else { return false }
        return value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
}

public struct EvidenceFile: Sendable {
    public let url: URL
    package let representation: EvidenceRepresentation
    package let version: Int64
    package let sha256: String
    package let released: Bool

    package static func stagedOriginal(url: URL, version: Int64, sha256: String, released: Bool) -> EvidenceFile {
        .init(url: url, representation: .original, version: version, sha256: sha256, released: released)
    }
    public func discard() { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }
}

package struct RetainedAttachment: Hashable, Sendable {
    package let project: OpaqueID
    let attachment: OpaqueID
    let task: OpaqueID?
    package let name: String
    package let version: Int64
    package let bytes: Int64
    package let sha256: String

    package init(_ attachment: OpaqueID, in scope: (project: OpaqueID, task: OpaqueID?), name: String, object: (version: Int64, bytes: Int64, sha256: String)) {
        (self.attachment, project, task, self.name) = (attachment, scope.project, scope.task, name)
        (version, bytes, sha256) = object
    }
}

public struct EvidenceReader: Sendable {
    let client: ChecklistClient

    public init(client: ChecklistClient) { self.client = client }

    private struct LeaseRequest {
        let project: String
        let name: String
        let representation: EvidenceRepresentation
        let scope: InstallationScope
        let form: String
        let fields: [String: WatchValue]
    }

    package func read(_ target: EvidenceTarget, as representation: EvidenceRepresentation,
                      maximumBytes: Int64? = nil) async throws -> EvidenceFile {
        if let retained = target.retained {
            guard representation == .original else { throw WatchIssue.unsupported }
            if let maximumBytes, retained.bytes > maximumBytes { throw ClientError.responseTooLarge }
            return try await readRetained(retained)
        }
        let scope = try await client.currentScope()
        let initial = try await metadata(target, representation: representation)
        return try await readLease(.init(project: target.ticket.project, name: target.name, representation: representation,
                                   scope: scope, form: "\(target.attachment):\(representation.rawValue)", fields: [
            "attachment_id": .string(target.attachment), "representation": .string(representation.rawValue),
        ]), verify: {
            guard try await client.currentScope() == scope,
                  try await metadata(target, representation: representation) == initial,
                  try await client.currentScope() == scope else { throw WatchIssue.changed }
        }) { lease in
            let verified = try grant(lease, target: target, observed: initial, representation: representation, scope: scope)
            if let maximumBytes, verified.bytes > maximumBytes { throw ClientError.responseTooLarge }
            return verified
        }
    }

    package func readRetained(_ target: RetainedAttachment) async throws -> EvidenceFile {
        let scope = try await client.currentScope()
        let project = target.project.rawValue
        let attachment = target.attachment.rawValue
        return try await readLease(.init(project: project, name: target.name, representation: .original, scope: scope,
                                   form: "\(attachment):original:\(target.version)", fields: [
            "attachment_id": .string(attachment), "representation": .string("original"),
            "object_version": .integer(target.version),
        ]), verify: {
            guard try await client.currentScope() == scope else { throw WatchIssue.changed }
        }) { lease in
            // The server flattens current attachment fields and overlays the exact leased object fields.
            guard lease["id"].string.opaqueID == target.attachment, lease["project_id"].string.opaqueID == target.project,
                  let task = lease["task_id"].string, !task.isEmpty,
                  target.task.map({ $0 == task.opaqueID }) != false else { throw WatchIssue.denied }
            guard lease["mode"].string == "managed", lease["unlinked"].bool == false,
                  lease["object_id"].string.flatMap(UUID.init(uuidString:)) != nil,
                  lease["representation"].string == "original", lease["object_version"].integer == target.version,
                  lease["sha256"].string == target.sha256, lease["size"].integer == target.bytes,
                  lease["offset"].integer == 0, lease["length"].integer == target.bytes,
                  lease["next_offset"].integer == target.bytes, lease["eof"].bool == true,
                  lease["chunk_sha256"].string == target.sha256 else { throw WatchIssue.changed }
            let grant = try Self.transferGrant(lease["transfer"], project: project, scope: scope, bytes: target.bytes,
                                               digest: target.sha256)
            guard let expiry = lease["read_hold_expires_at"].string.flatMap(Self.date),
                  grant.expiresAt <= expiry else { throw WatchIssue.changed }
            return grant
        }
    }

    private func readLease(_ request: LeaseRequest, verify: @Sendable () async throws -> Void,
                           grant: (WatchValue) throws -> TransferGrant) async throws -> EvidenceFile {
        let lease = try await sendWatchCommand(client, method: "attachment_read", project: request.project,
                                               form: request.form, fields: request.fields, verify: verify)
        guard let hold = lease["read_hold_id"].string, UUID(uuidString: hold) != nil else {
            throw ClientError.invalidResponse
        }
        let result: Result<(url: URL, version: Int64, digest: String), any Error>
        do {
            let grant = try grant(lease)
            let version = try lease.requiredRevision("object_version")
            let url = try await verifiedFile(grant, name: request.name, type: lease["content_type"].string)
            do {
                try await verify()
                result = .success((url, version, grant.sha256))
            } catch {
                try? FileManager.default.removeItem(at: url.deletingLastPathComponent())
                throw error
            }
        } catch {
            result = .failure(error)
        }
        // Dismissal cancels the download, and the exact acquired hold still gets a release attempt.
        let release = Task.detached {
            (try? await sendWatchCommand(client, method: "attachment_read_release", project: request.project, form: hold,
                                         fields: ["read_hold_id": .string(hold)]) {
                guard try await client.currentScope() == request.scope else { throw WatchIssue.denied }
            })?["read_hold_id"].string.opaqueID == hold.opaqueID
        }
        let released = await release.value
        let file = try result.get()
        let verified = EvidenceFile(url: file.url, representation: request.representation, version: file.version,
                                    sha256: file.digest, released: released)
        if Task.isCancelled { verified.discard(); throw CancellationError() }
        return verified
    }

    public func metadata(_ target: EvidenceTarget, representation: EvidenceRepresentation) async throws -> WatchValue {
        let metadata = try await client.read(.init(["v1", "queries", "attachment_read"], arguments: [
            .init(name: "project_id", value: target.ticket.project),
            .init(name: "attachment_id", value: target.attachment),
        ], projectID: target.ticket.project, reusable: false)).decode(WatchValue.self)
        guard metadata["id"].string.opaqueID == target.attachment.opaqueID, metadata["project_id"].string.opaqueID == target.ticket.project.opaqueID,
              metadata["task_id"].string.opaqueID == target.ticket.id.opaqueID else { throw WatchIssue.denied }
        guard let revision = metadata["revision"].integer, revision > 0,
              target.revision.map({ $0 == revision }) != false,
              target.sha256.map({ $0 == metadata["sha256"].string }) != false,
              target.objectVersion.map({ metadata["object_version"].integer == nil ||
                  $0 == metadata["object_version"].integer }) != false else { throw WatchIssue.changed }
        guard metadata["mode"].string == "managed" else { throw WatchIssue.unsupported }
        guard metadata["unlinked"].bool != true else { throw WatchIssue.missing }
        if representation == .original {
            guard metadata["availability"].string == "available" else { throw WatchIssue.missing }
        }
        return metadata
    }

    func grant(_ lease: WatchValue, target: EvidenceTarget, observed: WatchValue,
               representation: EvidenceRepresentation, scope: InstallationScope) throws -> TransferGrant {
        guard lease["id"].string.opaqueID == target.attachment.opaqueID, lease["project_id"].string.opaqueID == target.ticket.project.opaqueID,
              lease["task_id"].string.opaqueID == target.ticket.id.opaqueID else { throw WatchIssue.denied }
        guard lease["revision"].integer == observed["revision"].integer,
              let version = lease["object_version"].integer, version > 0,
              let digest = lease["sha256"].string, EvidenceTarget.isDigest(digest),
              let bytes = lease["size"].integer, bytes >= 0,
              lease["length"].integer == bytes, lease["offset"].integer == 0,
              lease["eof"].bool == true, lease["unlinked"].bool != true else { throw WatchIssue.changed }
        switch representation {
        case .original:
            guard digest == observed["sha256"].string, bytes == observed["size"].integer,
                  target.objectVersion.map({ $0 == version }) != false,
                  lease["representation"].string.map({ $0 == "original" }) != false else { throw WatchIssue.changed }
        case .preview:
            // An unlabeled grant can be a server fallback to the original.
            // Admit it only when its digest proves the selected preview.
            let preview = target.previewSHA256 ?? observed["preview_sha256"].string
            if let preview, preview != digest { throw WatchIssue.changed }
            guard lease["representation"].string == "preview" ||
                    (preview == digest && digest != observed["sha256"].string) else { throw WatchIssue.unsupported }
        }
        return try Self.transferGrant(lease["transfer"], project: target.ticket.project, scope: scope, bytes: bytes,
                                      digest: digest)
    }

    public static func transferGrant(_ transfer: WatchValue, project: String, scope: InstallationScope, bytes: Int64,
                              digest: String) throws -> TransferGrant {
        guard bytes >= 0 else { throw ClientError.invalidResponse }
        guard let url = transfer["url"].string.flatMap(URL.init(string:)),
              let expiry = transfer["expires_at"].string.flatMap(Self.date) else { throw ClientError.invalidResponse }
        guard expiry > Date() else { throw WatchIssue.expired }
        let headers = transfer["headers"].fields
        let strings = headers.compactMapValues(\.string)
        guard headers.count == strings.count else { throw ClientError.invalidResponse }
        return TransferGrant(url: url, scope: scope, projectID: project, payload: .init(bytes: bytes, sha256: digest),
                             expiresAt: expiry, headers: strings)
    }

    package func verifiedFile(_ grant: TransferGrant, name: String, type: String?) async throws -> URL {
        let url = try Self.stagingURL(name: name, type: type)
        do {
            let file = try FileHandle(forWritingTo: url)
            defer { try? file.close() }
            try await client.download(grant, toStagingFile: file)
            try Task.checkCancellation()
            return url
        } catch {
            try? FileManager.default.removeItem(at: url.deletingLastPathComponent())
            if error as? ClientError == .invalidRequest, grant.expiresAt <= .now { throw WatchIssue.expired }
            throw error
        }
    }

    private static func stagingURL(name: String, type: String?) throws -> URL {
        let ext: String? = switch type {
        case "image/png": "png"
        case "image/jpeg": "jpeg"
        case "application/pdf": "pdf"
        default: nil
        }
        let safe = (ext ?? (name as NSString).pathExtension).lowercased()
        let valid = (1...10).contains(safe.utf8.count) && safe.utf8.allSatisfy {
            (48...57).contains($0) || (97...122).contains($0)
        }
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        let file = directory.appendingPathComponent(valid ? "Evidence." + safe : "Evidence", isDirectory: false)
        guard FileManager.default.createFile(atPath: file.path, contents: nil, attributes: [.posixPermissions: 0o600]) else {
            try? FileManager.default.removeItem(at: directory)
            throw ClientError.invalidResponse
        }
        return file
    }

    private static func date(_ value: String) -> Date? {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = formatter.date(from: value) { return date }
        formatter.formatOptions = [.withInternetDateTime]
        return formatter.date(from: value)
    }
}

public func sendWatchCommand(_ client: ChecklistClient, method: String, project: String, form: String,
                      fields: [String: WatchValue], verify: @Sendable () async throws -> Void) async throws -> WatchValue {
    let receipt = try await client.sendOwnerCommand(.init(
        method: method, target: .init(projectID: project, form: method + ":" + form),
        arguments: JSONEncoder().encode(fields.merging(["project_id": .string(project)]) { current, _ in current }),
        bodyFields: .init(projectID: true)
    ), verifyTarget: verify)
    let result = try JSONDecoder().decode(WatchValue.self, from: receipt.body)
    guard ["succeeded", "committed"].contains(receipt.outcome) else {
        let code = result["error"]["code"].string
        let status: Int = switch code {
        case "REVISION_CONFLICT", "TARGET_CHANGED": 412
        case "NOT_FOUND": 404
        case "FORBIDDEN", "UNAUTHORIZED", "HUMAN_CHANNEL_REQUIRED", "SCOPE_DENIED": 403
        case "OBJECT_UNAVAILABLE", "READ_HOLD_EXPIRED", "ATTACHMENT_READ_EXPIRED": 410
        case "PREVIEW_UNAVAILABLE", "UNSUPPORTED_REPRESENTATION": 415
        default: 409
        }
        throw ClientError.refused(status: status, code: code)
    }
    return result["data"]
}
