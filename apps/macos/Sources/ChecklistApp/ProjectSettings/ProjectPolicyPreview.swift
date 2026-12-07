import ChecklistOwner
import ChecklistTransport
import Foundation

struct ProjectPolicyChange: Equatable, Sendable {
    let policy: WatchValue
    let mode: String

    func propose(_ basis: ProjectRevision) -> ProjectCommand {
        ProjectCommand(method: "policy_propose", project: basis.project, subject: basis.project,
                       fields: ["policy": policy, "mode": .string(mode)], basis: basis)
    }
}

struct ProjectPolicyPreview {
    let draft: ProjectPolicyChange
    let data: WatchValue
    private let proposal: String
    private let digest: String

    init(_ data: WatchValue, draft: ProjectPolicyChange, basis: ProjectRevision) throws {
        guard data["project_id"].string.opaqueID == basis.project.opaqueID,
              data["project_revision"].integer == basis.revision, data["mode"].string == draft.mode
        else { throw ClientError.stale }
        proposal = try data.requiredText("id")
        digest = try data.requiredText("digest")
        guard UUID(uuidString: proposal) != nil, isIconDigest(digest) else { throw ClientError.invalidResponse }
        self.draft = draft
        self.data = data
    }

    func apply(_ basis: ProjectRevision, reason: String, current draft: ProjectPolicyChange) throws -> ProjectCommand {
        guard self.draft == draft, data["project_id"].string.opaqueID == basis.project.opaqueID,
              data["project_revision"].integer == basis.revision else { throw ClientError.stale }
        return .bound("policy_apply", basis, [
            "proposal_id": .string(proposal), "digest": .string(digest), "reason": .string(reason)
        ])
    }
}
