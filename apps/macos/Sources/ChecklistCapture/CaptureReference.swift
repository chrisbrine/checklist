import ChecklistFileReferences
import ChecklistOwner
import ChecklistTransport
import Darwin
import Foundation

struct CaptureWorkspace: Codable, Equatable, Sendable {
    let project: String
    let revision: Int64
    let binding: WorkspaceBinding
    let scope: InstallationScope

    static func read(_ project: String, using client: ChecklistClient) async throws -> Self {
        let scope = try await client.currentProjectScope(project)
        let settings = try await client.ownerRead(["v1", "projects", project, "settings"], project: project)
        guard settings["id"].string.opaqueID == project.opaqueID, settings["archived"].bool != true,
              try await client.currentProjectScope(project) == scope else { throw ClientError.stale }
        guard settings["workspace_binding"] != .null else { throw FileReferenceError.workspaceNotBound }
        return try Self(project: project, revision: settings.requiredRevision(),
                        binding: WorkspaceBinding(settings["workspace_binding"]), scope: scope)
    }
}

/// Only the private native capture draft retains the selection. Neither the
/// ticket fields nor the reference command contain a filesystem location.
struct CaptureReference: Codable, Equatable, Identifiable, Sendable {
    let id: UUID
    let workspace: CaptureWorkspace
    private let url: URL
    private let identity: FileIdentity
    private let digest: String

    var name: String { url.lastPathComponent }
    var feature: DraftScope { .init(projectID: workspace.project, form: "capture-reference:" + id.uuidString) }

    private struct FileIdentity: Codable, Equatable, Sendable {
        let device: dev_t
        let inode: ino_t
        let size: Int64
        let changed: Int
        let nanos: Int

        init(_ info: stat) {
            device = info.st_dev
            inode = info.st_ino
            size = info.st_size
            changed = info.st_ctimespec.tv_sec
            nanos = info.st_ctimespec.tv_nsec
        }
    }

    static func select(_ url: URL, in workspace: CaptureWorkspace) async throws -> Self {
        try Task.checkCancellation()
        guard SignedMachineProof.isCleanBasename(url.lastPathComponent) else { throw FileReferenceError.invalidProof }
        return try CaptureStaging.withFile(url) { file, info in
            try Self(id: UUID(), workspace: workspace, url: url, identity: FileIdentity(info),
                     digest: CaptureStaging.digest(file, info: info))
        }
    }

    func verify(project: String, using client: ChecklistClient) async throws {
        try await checkSelection(in: CaptureWorkspace.read(project, using: client))
    }

    func checkSelection(in current: CaptureWorkspace) throws {
        guard current == workspace else { throw ClientError.stale }
        try Task.checkCancellation()
        try CaptureStaging.withFile(url) { _, info in
            guard FileIdentity(info) == identity else { throw FileReferenceError.fileChanged }
        }
    }

    func send(to ticket: WatchID, revision: Int64, using service: FileReferenceService) async throws -> OwnerResult {
        guard ticket.project.opaqueID == workspace.project.opaqueID else { throw ClientError.stale }
        let target = FileProofSignInput.Target(projectID: ticket.project, taskID: ticket.id,
                                               expectedTicketRevision: revision, kind: .file, url: url)
        let capture = FileReferenceService.Capture(target: target, feature: feature, binding: workspace.binding,
                                                    scope: workspace.scope) { file in
            guard file.name == name, file.size == identity.size, file.sha256 == digest, file.kind == .file
            else { throw FileReferenceError.fileChanged }
        }
        return try await service.saveCapture(capture) {
            let row = try await service.client.ownerRead(["v1", "projects", ticket.project, "tickets", ticket.id],
                                                         project: ticket.project)
            guard row["project_id"].string.opaqueID == ticket.project.opaqueID,
                  row["id"].string.opaqueID == ticket.id.opaqueID, row["revision"].integer == revision,
                  row["trashed"].bool != true, row["purged"].bool != true else { throw ClientError.stale }
            try await verify(project: ticket.project, using: service.client)
        }
    }
}

struct CaptureReferenceCompletion: Codable, Equatable, Sendable {
    let feature: DraftScope
    let command: String
}
