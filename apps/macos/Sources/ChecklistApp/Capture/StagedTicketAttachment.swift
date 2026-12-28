import ChecklistOwner
import ChecklistTransport
import Foundation

public struct StagedTicketAttachment: Codable, Equatable, Identifiable, Sendable {
    public let id: UUID
    public let name: String
    let bytes: Int64
    let digest: String

    public static func select(_ url: URL) async throws -> Self {
        try Task.checkCancellation()
        return try CaptureStaging.application.copy(url)
    }

    public func discard() {
        CaptureStaging.application.discard(id)
    }

    public func send(to ticket: WatchID, using client: ChecklistClient, displayedRevision: Int64? = nil) async throws -> OwnerResult {
        try await CaptureAttachmentTransfer(file: self, ticket: ticket, client: client).send(displayedRevision: displayedRevision)
    }

    public func acknowledge(_ command: String, ticket: WatchID, using client: ChecklistClient) async throws {
        try await CaptureAttachmentTransfer(file: self, ticket: ticket, client: client).acknowledge(command)
    }
}

struct CaptureAttachmentTransfer: Sendable {
    let file: StagedTicketAttachment
    let ticket: WatchID
    let client: ChecklistClient
    var staging = CaptureStaging.application

    var target: DraftScope { .init(projectID: ticket.project, form: "ticket-attachment:" + file.id.uuidString) }
    private var reserveTarget: DraftScope { .init(projectID: ticket.project, form: target.form + ":reserve") }

    func send(displayedRevision: Int64? = nil) async throws -> OwnerResult {
        let scope = try await client.currentScope()
        let proof = try await readyUpload(scope: scope, displayedRevision: displayedRevision)
        let action = try OwnerAction("attachment_add", project: ticket.project, subject: file.id.uuidString,
                                     fields: proof.fields(for: ticket, file: file)) { [self] in
            try await verify(proof.revision)
        }
        do {
            let result = try await action.captureSubmit(using: client, scope: scope, target: target)
            if case .committed(_, let row) = result { try proof.checkAttachment(row, ticket: ticket, file: file) }
            return result
        } catch let error as ClientError {
            if case .refused = error, try await client.featureCommand(for: target) == nil {
                try await saveProof(nil)
            }
            throw error
        }
    }

    func acknowledge(_ command: String) async throws {
        if let current = try await client.featureCommand(for: target) {
            guard current.id.opaqueID == command.opaqueID, try await loadProof() != nil else { throw ClientError.stale }
            try await client.retireFeature(target, commandID: command, removeDraft: true)
        }
        staging.discard(file.id)
    }

    private func readyUpload(scope: InstallationScope, displayedRevision: Int64?) async throws -> CaptureUploadedFile {
        let proof = try await loadProof()
        if try await client.featureCommand(for: target) != nil {
            guard let proof else { throw ClientError.stale }
            return proof
        }
        // A journaled command above must recover with its own proof, even after a refresh.
        let revision = try await readRevision()
        if let displayedRevision, revision != displayedRevision { throw WatchIssue.changed }
        if let proof, proof.revision == revision, proof.expiresAt > Date() { return proof }
        return try await transfer(revision: revision, scope: scope)
    }

    private func transfer(revision: Int64, scope: InstallationScope) async throws -> CaptureUploadedFile {
        let action = try OwnerAction("upload_reserve", project: ticket.project, subject: file.id.uuidString,
                                     fields: reserveFields, route: ["v1", "projects", ticket.project, "uploads"]) { [self] in
            try await verify(revision)
        }
        let (command, result) = try await reserve(action, scope: scope)
        let proof = try CaptureUploadedFile(result, ticket: ticket, revision: revision, file: file)
        let grant = try EvidenceReader.transferGrant(result["transfer"], project: ticket.project, scope: scope,
                                                      bytes: file.bytes, digest: file.digest)
        // A reservation alone cannot publish an attachment. Retire its receipt
        // before PUT; if PUT loses its reply a later attempt uses fresh staging.
        try await client.retireFeature(reserveTarget, commandID: command)
        try await client.upload(staging.location(file.id), with: grant)
        try await saveProof(proof)
        return proof
    }

    private func reserve(_ action: OwnerAction, scope: InstallationScope) async throws -> (String, WatchValue) {
        var result = try await action.captureSubmit(using: client, scope: scope, target: reserveTarget)
        if case .committed(let command, let row) = result, row["transfer"].fields.isEmpty {
            // A retained reservation receipt has no presigned credentials.
            try await client.retireFeature(reserveTarget, commandID: command)
            result = try await action.send(using: client, scope: scope, feature: .init(scope: reserveTarget))
        }
        guard case .committed(let command, let row) = result else { throw ClientError.outcomeUnknown(result.id) }
        guard !row["transfer"].fields.isEmpty else { throw CaptureInputError.transferUnavailable }
        return (command, row)
    }

    private var reserveFields: [String: WatchValue] {
        ["task_id": .string(ticket.id), "kind": .string("attachment"), "name": .string(file.name),
         "size": .integer(file.bytes), "sha256": .string(file.digest)]
    }

    private func readRevision() async throws -> Int64 {
        let row = try await client.ownerRead(["v1", "projects", ticket.project, "tickets", ticket.id], project: ticket.project)
        guard row["id"].string.opaqueID == ticket.id.opaqueID,
              row["project_id"].string.opaqueID == ticket.project.opaqueID,
              row["trashed"].bool != true, row["purged"].bool != true else { throw ClientError.stale }
        return try row.requiredRevision()
    }

    private func verify(_ revision: Int64) async throws {
        guard try await readRevision() == revision else { throw ClientError.stale }
    }

    private func loadProof() async throws -> CaptureUploadedFile? {
        guard let data = try await client.draft(for: target) else { return nil }
        let proof = try JSONDecoder().decode(CaptureUploadedFile?.self, from: data)
        guard proof.map({ $0.ticket.opaqueID == ticket.id.opaqueID }) != false else { throw ClientError.stale }
        return proof
    }

    private func saveProof(_ proof: CaptureUploadedFile?) async throws {
        try await client.saveDraft(JSONEncoder().encode(proof), target: target)
    }
}
