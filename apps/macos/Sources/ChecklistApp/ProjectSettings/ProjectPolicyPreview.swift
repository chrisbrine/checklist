import ChecklistOwner
import ChecklistTransport
import Foundation

package struct ProjectPolicyChange: Equatable, Sendable {
    package let policy: WatchValue
    package let mode: String

    package init(policy: WatchValue, mode: String) { self.policy = policy; self.mode = mode }

    package func propose(_ basis: ProjectRevision) -> ProjectCommand {
        ProjectCommand(method: "policy_propose", project: basis.project, subject: basis.project,
                       fields: ["policy": policy, "mode": .string(mode)], basis: basis)
    }
}

package struct ProjectPolicyPreview {
    package let draft: ProjectPolicyChange
    package let data: WatchValue
    private let proposal: String
    private let digest: String

    package init(_ data: WatchValue, draft: ProjectPolicyChange, basis: ProjectRevision) throws {
        guard data["project_id"].string.opaqueID == basis.project.opaqueID,
              data["project_revision"].integer == basis.revision, data["mode"].string == draft.mode
        else { throw ClientError.stale }
        proposal = try data.requiredText("id")
        digest = try data.requiredText("digest")
        guard UUID(uuidString: proposal) != nil, isIconDigest(digest) else { throw ClientError.invalidResponse }
        self.draft = draft
        self.data = data
    }

    package func apply(_ basis: ProjectRevision, reason: String, current draft: ProjectPolicyChange) throws -> ProjectCommand {
        guard self.draft == draft, data["project_id"].string.opaqueID == basis.project.opaqueID,
              data["project_revision"].integer == basis.revision else { throw ClientError.stale }
        return .bound("policy_apply", basis, [
            "proposal_id": .string(proposal), "digest": .string(digest), "reason": .string(reason)
        ])
    }
}
