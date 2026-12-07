import ChecklistOwner
import ChecklistTransport
import Foundation

@MainActor
final class MediaIntakeUpload {
    private struct Command {
        let action: OwnerAction
        let scope: InstallationScope
        var pendingID: String?
    }

    private struct Destination {
        let upload: String
        let object: String
        let version: Int64
        let size: Int64
        let digest: String

        init(_ value: WatchValue, size: Int64, digest: String) throws {
            upload = try value.requiredText("upload_id")
            object = try value.requiredText("object_id")
            version = try value.requiredRevision("object_version")
            self.size = size
            self.digest = digest
            guard UUID(uuidString: upload) != nil, UUID(uuidString: object) != nil,
                  value["size"].integer == size, value["sha256"].string == digest else { throw WatchIssue.changed }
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
    private var reserve: Command?
    private var reservation: WatchValue?
    private var commit: Command?
    private var destination: Destination?
    private var source: WatchValue?

    init(api: MediaClient, roundID: String, file: URL) {
        self.api = api
        self.roundID = roundID
        self.file = file
    }

    func readSource() async throws -> WatchValue {
        let scope = try await api.client.currentScope()
        guard reserve?.scope == nil || reserve?.scope == scope else { throw ClientError.stale }
        if let source { return source }
        if commit != nil { return try await finish() }
        let accessed = file.startAccessingSecurityScopedResource()
        defer { if accessed { file.stopAccessingSecurityScopedResource() } }
        let (size, digest) = try await AnswerFileUpload.hash(file)
        if reserve == nil { reserve = try reservationCommand(scope: scope, size: size, digest: digest) }
        let exact = try await reserved()
        let destination = try Destination(exact, size: size, digest: digest)
        let grant = try EvidenceReader.transferGrant(exact["transfer"], project: api.project, scope: scope,
                                                      bytes: size, digest: digest)
        try await api.client.upload(file, with: grant)
        self.destination = destination
        commit = try commitCommand(destination, scope: scope)
        return try await finish()
    }

    private func reserved() async throws -> WatchValue {
        if let reservation { return reservation }
        guard var reserve else { throw ClientError.invalidRequest }
        let result = try await submit(reserve)
        switch result {
        case .pending(let id):
            reserve.pendingID = id
            self.reserve = reserve
            throw ClientError.outcomeUnknown(id)
        case .committed(_, let data):
            reservation = data
            return data
        }
    }

    private func finish() async throws -> WatchValue {
        guard var commit, let destination else { throw ClientError.invalidRequest }
        let result = try await submit(commit)
        switch result {
        case .pending(let id):
            commit.pendingID = id
            self.commit = commit
            throw ClientError.outcomeUnknown(id)
        case .committed(_, let data):
            let source = try destination.source(data)
            self.source = source
            return source
        }
    }

    private func submit(_ command: Command) async throws -> OwnerResult {
        guard try await api.client.currentScope() == command.scope else { throw ClientError.stale }
        if let id = command.pendingID {
            let result = try await OwnerResult.recover(id, project: api.project, using: api.client, scope: command.scope)
            if case .committed = result { return result }
            return try await command.action.retry(id, using: api.client, scope: command.scope)
        }
        return try await command.action.send(using: api.client, scope: command.scope)
    }

    private var path: [String] { ["v1", "projects", api.project, "uploads"] }

    private func reservationCommand(scope: InstallationScope, size: Int64, digest: String) throws -> Command {
        let name = file.lastPathComponent
        let subject = Data("\(roundID)\n\(name)\n\(digest)".utf8).ownerDigest
        let action = try OwnerAction("upload_reserve", project: api.project, subject: subject,
            fields: ["kind": .string("media"), "name": .string(name), "size": .integer(size),
                     "sha256": .string(digest)], route: path, verify: verifyRound)
        return Command(action: action, scope: scope)
    }

    private func commitCommand(_ destination: Destination, scope: InstallationScope) throws -> Command {
        let id = destination.upload
        let action = try OwnerAction("upload_commit", project: api.project, subject: id,
            fields: ["upload_id": .string(id)], route: path + [id, "commit"], verify: verifyRound)
        return Command(action: action, scope: scope)
    }

    private var verifyRound: @Sendable () async throws -> Void {
        { [api, roundID] in
            let round = try await api.exact(.roundHeader(roundID))
            guard round["state"].string == "draft" else { throw WatchIssue.changed }
        }
    }
}
