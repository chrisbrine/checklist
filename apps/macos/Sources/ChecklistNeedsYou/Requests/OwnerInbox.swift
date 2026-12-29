import ChecklistOwner
import ChecklistTransport

public struct OwnerInboxTarget: Hashable, Sendable {
    let id: InboxEntry.ID
    package var isApproval: Bool { id.kind == .approval }
    package let requestTarget: RequestTarget?

    public init?(project: String, request: String, review: String?) {
        guard !project.isEmpty, !request.isEmpty else { return nil }
        id = .init(project: project, kind: .request, id: request)
        requestTarget = RequestTarget(project: project.opaqueID, request: request.opaqueID, review: review.opaqueID)
    }

    public init?(project: String, kind: String, id: String) {
        guard !project.isEmpty, !id.isEmpty, let parsed = InboxEntry.Kind(rawValue: kind) else { return nil }
        self.id = .init(project: project, kind: parsed, id: id)
        requestTarget = parsed == .request ? RequestTarget(project: project.opaqueID, request: id.opaqueID) : nil
    }
}
