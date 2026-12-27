import ChecklistOwner
import ChecklistTransport
import Foundation

/// Verified project workspace binding returned by `GET /v1/projects/{project_id}/settings`.
/// Contains zero host filesystem paths; only the machine host maps `root_ref` to its enrolled folder.
package struct WorkspaceBinding: Codable, Equatable, Hashable, Sendable {
    package struct Machine: Codable, Equatable, Hashable, Sendable {
        package let id: String
        package let generation: Int64
        package let grantGeneration: Int64

        package init(id: String, generation: Int64, grantGeneration: Int64) {
            (self.id, self.generation, self.grantGeneration) = (id, generation, grantGeneration)
        }
    }

    package struct Root: Codable, Equatable, Hashable, Sendable {
        package let ref: String
        package let fingerprint: String

        package init(ref: String, fingerprint: String) {
            (self.ref, self.fingerprint) = (ref, fingerprint)
        }
    }

    package let revision: Int64
    package let label: String
    package let machine: Machine
    package let root: Root

    package var machineID: String { machine.id }
    package var machineGeneration: Int64 { machine.generation }
    package var machineGrantGeneration: Int64 { machine.grantGeneration }
    package var rootRef: String { root.ref }
    package var rootFingerprint: String { root.fingerprint }

    package init(revision: Int64, label: String, machine: Machine, root: Root) throws {
        let trimmed = label.trimmingCharacters(in: .whitespacesAndNewlines)
        guard revision > 0, !trimmed.isEmpty, trimmed.utf8.count <= 200,
              !machine.id.isEmpty, machine.generation > 0, machine.grantGeneration > 0,
              root.ref.isWireUUID, root.fingerprint.isDigest else {
            throw FileReferenceError.invalidProof
        }
        self.revision = revision
        self.label = trimmed
        self.machine = machine
        self.root = root
    }

    package init(_ value: WatchValue) throws {
        let machine = try Machine(
            id: value.requiredText("machine_id"),
            generation: value.requiredRevision("machine_generation"),
            grantGeneration: value.requiredRevision("machine_grant_generation")
        )
        let root = try Root(
            ref: value.requiredText("root_ref"),
            fingerprint: value.requiredText("root_fingerprint")
        )
        try self.init(
            revision: value.requiredRevision("revision"),
            label: value.requiredText("label"),
            machine: machine,
            root: root
        )
    }

    package static func read(project: String, using client: ChecklistClient) async throws -> Self {
        let settings = try await client.ownerRead(["v1", "projects", project, "settings"], project: project)
        guard settings["id"].string.opaqueID == project.opaqueID else { throw ClientError.stale }
        let binding = settings["workspace_binding"]
        guard binding != .null else { throw FileReferenceError.workspaceNotBound }
        return try Self(binding)
    }
}
