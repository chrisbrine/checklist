import ChecklistTransport
import CryptoKit
import Foundation

struct AnswerFileUpload: Sendable {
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

    let request: OwnerRequest
    let question: RequestFileQuestion
    let client: ChecklistClient

    func stage(_ file: URL) async throws -> Result {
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
        let reservation = try await reserve.send(using: client, scope: scope)
        guard case .committed(_, let upload) = reservation else { throw ClientError.outcomeUnknown(reservation.id) }
        let uploadID = try upload.requiredText("upload_id")
        guard UUID(uuidString: uploadID) != nil,
              upload["size"].integer == size, upload["sha256"].string == digest else { throw WatchIssue.changed }
        let answer = try AnswerFile(objectID: upload.requiredText("object_id"),
                                    objectVersion: upload.requiredRevision("object_version"), sha256: digest, name: name)
        let transfer = upload["transfer"]
        let date = ISO8601DateFormatter()
        date.formatOptions.insert(.withFractionalSeconds)
        let expires = try transfer.requiredText("expires_at")
        guard let url = transfer["url"].string.flatMap(URL.init(string:)),
              let expiry = date.date(from: expires) ?? ISO8601DateFormatter().date(from: expires),
              transfer["headers"].fields.count == transfer["headers"].fields.compactMapValues(\.string).count
        else { throw ClientError.invalidResponse }
        try await client.upload(file, with: .init(url: url, scope: scope, projectID: project,
                                                 payload: .init(bytes: size, sha256: digest), expiresAt: expiry,
                                                 headers: transfer["headers"].fields.compactMapValues(\.string)))
        let commit = try OwnerAction("upload_commit", project: project, subject: uploadID,
                                     fields: ["upload_id": .string(uploadID)], route: base + [uploadID, "commit"], verify: verify)
        let final = try await commit.send(using: client, scope: scope)
        switch final {
        case .pending(let id): return .pending(.init(id: id, questionID: question.id, file: answer))
        case .committed(_, let object): return try .uploaded(answer.validated(by: object))
        }
    }

    private static func hash(_ file: URL) async throws -> (Int64, String) {
        // Hash the explicitly selected file in bounded chunks. The shared upload
        // path checks these same bytes and hash again before allowing commit.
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
