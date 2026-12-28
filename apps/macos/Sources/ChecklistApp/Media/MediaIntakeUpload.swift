import ChecklistOwner
import ChecklistTransport
import Darwin
import Foundation

@MainActor
package final class MediaIntakeUpload {
    private struct Reservation {
        let command, upload, object, digest: String
        let version, size: Int64
        let binding: WatchValue
        private static let bindingKeys = ["upload_id", "object_id", "object_series_id", "object_version",
                                          "size", "sha256", "expires_at", "state"]

        init(_ value: WatchValue, command: String, size: Int64, digest: String) throws {
            self.command = command
            upload = try value.requiredText("upload_id")
            object = try value.requiredText("object_id")
            version = try value.requiredRevision("object_version")
            self.size = size
            self.digest = digest
            binding = .object(value.ownerFields(Self.bindingKeys))
            guard UUID(uuidString: command) != nil, UUID(uuidString: upload) != nil, UUID(uuidString: object) != nil,
                  value["size"].integer == size, value["sha256"].string == digest else { throw WatchIssue.changed }
        }
        func reissued(_ value: WatchValue) throws -> WatchValue {
            guard binding == .object(value.ownerFields(Self.bindingKeys)) else { throw WatchIssue.changed }
            return value["transfer"]
        }
        func source(_ published: WatchValue) throws -> WatchValue {
            guard published["object_id"].string.opaqueID == object.opaqueID,
                  published["object_version"].integer == version,
                  published["sha256"].string == digest, published["state"].string == "published" else {
                throw WatchIssue.changed
            }
            return .object(["object_id": .string(object)])
        }
    }
    private let api: MediaClient
    private let roundID: String
    private let file: URL
    private let check: @Sendable () async throws -> Void
    private var scope: InstallationScope?
    private var reservation: Reservation?
    private var acceptedTransfer = false
    private var reissueUnavailable = false
    private var reading = false
    private var settled: (reserve: DraftScope, commit: DraftScope, commitID: String)?
    private var source: WatchValue?
    package var recoveryTag: Data?

    package init(api: MediaClient, roundID: String, file: URL, check: @escaping @Sendable () async throws -> Void = {}) {
        self.api = api
        self.roundID = roundID
        self.file = file
        self.check = check
    }

    /// Open only the inspected regular file and an exclusive, read-only snapshot.
    nonisolated package static func openSnapshot(_ original: URL, to copy: URL, inode: UInt64, size: Int64) throws -> (FileHandle, FileHandle) {
        let source = open(original.path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)
        guard source >= 0 else { throw WatchIssue.changed }
        let input = FileHandle(fileDescriptor: source, closeOnDealloc: true)
        var info = stat()
        guard fstat(source, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
              info.st_ino == inode, info.st_size == size else { throw WatchIssue.changed }
        let output = open(copy.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o400)
        guard output >= 0 else { throw WatchIssue.changed }
        return (input, FileHandle(fileDescriptor: output, closeOnDealloc: true))
    }

    package func readSource(matching expected: String? = nil) async throws -> WatchValue {
        guard !reading else { throw ClientError.stale }
        reading = true
        defer { reading = false }
        let scope = try await api.client.currentProjectScope(api.project)
        guard self.scope == nil || self.scope == scope else { throw ClientError.stale }
        self.scope = scope
        if let source, expected == nil { return source }
        let accessed = file.startAccessingSecurityScopedResource()
        defer { if accessed { file.stopAccessingSecurityScopedResource() } }
        let (size, digest) = try await UploadFile.hash(file)
        guard expected == nil || expected == digest else { throw WatchIssue.changed }
        if let source { return source }
        let reserve = try reserveTarget(digest)
        let (reservation, handle) = try await reserveUpload(reserve, scope: scope, size: size, digest: digest)
        return try await publish(reservation, original: handle, reserve: reserve, scope: scope)
    }

    private func reserveUpload(
        _ target: DraftScope, scope: InstallationScope, size: Int64, digest: String
    ) async throws -> (Reservation, WatchValue?) {
        if let reservation {
            guard reservation.digest == digest, reservation.size == size else { throw WatchIssue.changed }
            return (reservation, nil)
        }
        let known = try await api.client.featureCommand(for: target)?.id
        let action = try reservationCommand(target, size: size, digest: digest)
        let result = try await submit(action, target: target, scope: scope, existing: known)
        guard case .committed(let id, let data) = result else { throw ClientError.outcomeUnknown(result.id) }
        let reservation = try Reservation(data, command: id, size: size, digest: digest)
        self.reservation = reservation
        return (reservation, known == nil ? data["transfer"] : nil)
    }

    private func publish(
        _ reservation: Reservation, original: WatchValue?, reserve: DraftScope, scope: InstallationScope
    ) async throws -> WatchValue {
        let target = DraftScope(projectID: api.project, form: "intake-commit:" + reservation.upload)
        let known = try await api.client.featureCommand(for: target)?.id
        if known == nil && !acceptedTransfer {
            let handle: WatchValue
            if let original { handle = original }
            else { handle = try await freshTransfer(reservation, scope: scope) }
            try await upload(handle, reservation: reservation, scope: scope)
        }
        let commit = try commitCommand(reservation.upload)
        let result = try await submit(commit, target: target, scope: scope, existing: known)
        guard case .committed(let id, let data) = result else { throw ClientError.outcomeUnknown(result.id) }
        let source = try reservation.source(data)
        settled = (reserve, target, id)
        self.source = source
        return source
    }

    private func freshTransfer(_ reservation: Reservation, scope: InstallationScope) async throws -> WatchValue {
        guard !reissueUnavailable else { throw ClientError.invalidResponse }
        try await verifyRound()
        guard try await api.client.currentProjectScope(api.project) == scope else { throw ClientError.stale }
        let refreshed = try await api.client.reissueUpload(project: api.project, upload: reservation.upload,
            command: reservation.command, version: reservation.version, digest: reservation.digest)
        guard let refreshed else {
            reissueUnavailable = true
            throw ClientError.invalidResponse
        }
        return try reservation.reissued(refreshed)
    }

    private func upload(_ transfer: WatchValue, reservation: Reservation, scope: InstallationScope) async throws {
        try await verifyRound()
        let grant = try EvidenceReader.transferGrant(transfer, project: api.project, scope: scope,
                                                      bytes: reservation.size, digest: reservation.digest)
        let stagingPath = "/checklist-managed/staging/\(reservation.upload)/\(file.lastPathComponent)"
        guard grant.url.path.opaqueID == stagingPath.opaqueID else { throw WatchIssue.changed }
        try await api.client.upload(file, with: grant)
        acceptedTransfer = true
    }

    package var receipts: [DraftScope: String] {
        guard let settled, let reservation else { return [:] }
        return [settled.commit: settled.commitID, settled.reserve: reservation.command]
    }

    func acknowledge() async throws {
        guard let settled, let reservation else { return }
        guard let scope, try await api.client.currentProjectScope(api.project) == scope else { throw ClientError.stale }
        try await retire(settled.commit, id: settled.commitID)
        try await retire(settled.reserve, id: reservation.command)
        self.settled = nil
    }
    private func retire(_ target: DraftScope, id: String) async throws {
        if try await api.client.featureCommand(for: target) != nil {
            try await api.client.retireFeature(target, commandID: id)
        }
    }

    private func submit(
        _ action: OwnerAction, target: DraftScope, scope: InstallationScope, existing: String?
    ) async throws -> OwnerResult {
        guard try await api.client.currentProjectScope(api.project) == scope else { throw ClientError.stale }
        let result: OwnerResult
        if let existing {
            result = try await action.retry(existing, using: api.client, scope: scope, feature: target)
        } else {
            result = try await action.send(using: api.client, scope: scope, feature: .init(scope: target, content: recoveryTag))
        }
        guard try await api.client.currentProjectScope(api.project) == scope else { throw ClientError.stale }
        return result
    }

    private var path: [String] { ["v1", "projects", api.project, "uploads"] }
    private func reserveTarget(_ digest: String) throws -> DraftScope {
        let exact = try JSONEncoder().encode([roundID, file.lastPathComponent, digest])
        let subject = exact.ownerDigest
        let prefix = recoveryTag == nil ? "intake-reserve:" : "shared-intake-reserve:"
        return DraftScope(projectID: api.project, form: prefix + subject)
    }

    private func reservationCommand(_ target: DraftScope, size: Int64, digest: String) throws -> OwnerAction {
        try OwnerAction("upload_reserve", project: api.project, subject: target.form,
            fields: ["kind": .string("media"), "name": .string(file.lastPathComponent), "size": .integer(size),
                     "sha256": .string(digest)], route: path, verify: verifyRound)
    }

    private func commitCommand(_ id: String) throws -> OwnerAction {
        try OwnerAction("upload_commit", project: api.project, subject: id,
            fields: ["upload_id": .string(id)], route: path + [id, "commit"], verify: verifyRound)
    }

    private var verifyRound: @Sendable () async throws -> Void {
        { [api, roundID, check] in
            let round = try await api.exact(.roundHeader(roundID))
            guard round["state"].string == "draft" else { throw WatchIssue.changed }
            try await check()
        }
    }
}
