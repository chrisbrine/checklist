import ChecklistTransport
import CryptoKit
import Foundation

@MainActor public struct AnswerFileUpload {
    struct Pending: Codable, Equatable, Sendable {
        let id: String
        let questionID: String
        let file: AnswerFile

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.id.opaqueID == rhs.id.opaqueID && lhs.questionID.opaqueID == rhs.questionID.opaqueID && lhs.file == rhs.file
        }

        func recover(using client: ChecklistClient, request: OwnerRequest) async throws -> AnswerFile? {
            let current = try await OwnerRequest.read(client, entry: request.entry)
            guard current.fence == request.fence,
                  current.fileQuestions.contains(where: { $0.id.opaqueID == questionID.opaqueID }) else { throw WatchIssue.changed }
            let result = try await OwnerResult.recover(id, project: request.entry.id.project,
                                                       using: client, scope: client.currentScope())
            guard case .committed(_, let object) = result else { return nil }
            return try file.validated(by: object)
        }
    }

    enum Result: Sendable {
        case uploaded(AnswerFile), pending(Pending)
    }

    let file: URL
    let request: OwnerRequest
    let question: RequestFileQuestion
    let client: ChecklistClient
    private final class Reservation {
        var value: WatchValue?
        var scope: InstallationScope?
        var pending: String?
    }
    private let reservation = Reservation()
    func stage() async throws -> Result {
        let hasAccess = file.startAccessingSecurityScopedResource()
        defer { if hasAccess { file.stopAccessingSecurityScopedResource() } }
        guard question.kind != "directory", let ticket = request.record["task_id"].string,
              request.allowed.contains(.answer) || request.allowed.contains(.partial) else { throw ClientError.invalidRequest }
        let (size, digest) = try await Self.hash(file)
        let project = try request.entry.requiredProject()
        let scope = try await client.currentScope()
        let base = ["v1", "projects", project, "uploads"]
        let verify: @Sendable () async throws -> Void = {
            let current = try await OwnerRequest.read(client, entry: request.entry)
            guard current.fence == request.fence, current.fileQuestions.contains(question) else { throw WatchIssue.changed }
        }
        let name = file.lastPathComponent
        let reserve = try OwnerAction("upload_reserve", project: project, subject: request.draftScope.form + ":" + question.id,
                                      fields: ["task_id": .string(ticket), "kind": .string("attachment"),
                                               "size": .integer(size), "sha256": .string(digest), "name": .string(name)],
                                      route: base, verify: verify)
        let upload = try await reserved(reserve, scope: scope)
        let uploadID = try upload.requiredText("upload_id")
        guard UUID(uuidString: uploadID) != nil,
              upload["size"].integer == size, upload["sha256"].string == digest else { throw WatchIssue.changed }
        let answer = try AnswerFile(objectID: upload.requiredText("object_id"),
                                    objectVersion: upload.requiredRevision("object_version"), sha256: digest, name: name)
        let grant = try EvidenceReader.transferGrant(upload["transfer"], project: project, scope: scope,
                                                      bytes: size, digest: digest)
        try await client.upload(file, with: grant)
        let commit = try OwnerAction("upload_commit", project: project, subject: uploadID,
                                     fields: ["upload_id": .string(uploadID)], route: base + [uploadID, "commit"], verify: verify)
        let final = try await commit.send(using: client, scope: scope)
        switch final {
        case .pending(let id): return .pending(.init(id: id, questionID: question.id, file: answer))
        case .committed(_, let object): return try .uploaded(answer.validated(by: object))
        }
    }
    private func reserved(_ action: OwnerAction, scope: InstallationScope) async throws -> WatchValue {
        guard reservation.scope == nil || reservation.scope == scope else { throw ClientError.stale }
        reservation.scope = scope
        if let cached = reservation.value { return cached }
        let result = try await resolve(action, scope: scope)
        if case .pending(let id) = result { reservation.pending = id; throw ClientError.outcomeUnknown(id) }
        guard case .committed(_, let data) = result else { throw ClientError.invalidResponse }
        reservation.value = data
        return data
    }

    private func resolve(_ action: OwnerAction, scope: InstallationScope) async throws -> OwnerResult {
        guard let id = reservation.pending else { return try await action.send(using: client, scope: scope) }
        let result = try await OwnerResult.recover(id, project: request.entry.id.project, using: client, scope: scope)
        if case .committed = result { return result }
        return try await action.retry(id, using: client, scope: scope)
    }
    nonisolated public static func hash(_ file: URL) async throws -> (Int64, String) {
        let values = try file.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey])
        guard values.isRegularFile == true, values.isSymbolicLink != true, let length = values.fileSize,
              (0...536_870_912).contains(length) else { throw ClientError.invalidRequest }
        let handle = try FileHandle(forReadingFrom: file)
        defer { try? handle.close() }
        var digest = SHA256()
        var size = 0
        while let chunk = try handle.read(upToCount: 256 * 1024), !chunk.isEmpty {
            try Task.checkCancellation()
            size += chunk.count
            guard size <= length else { throw WatchIssue.changed }
            digest.update(data: chunk)
        }
        guard size == length else { throw WatchIssue.changed }
        return (Int64(size), digest.finalize().map { String(format: "%02x", $0) }.joined())
    }
}

private extension AnswerFile {
    func validated(by object: WatchValue) throws -> Self {
        guard object["state"].string == "published", object["object_id"].string.opaqueID == objectID.opaqueID,
              object["object_version"].integer == objectVersion, object["sha256"].string == sha256 else {
            throw WatchIssue.changed
        }
        return self
    }
}
