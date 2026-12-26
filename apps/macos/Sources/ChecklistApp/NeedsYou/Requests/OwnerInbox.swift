import ChecklistOwner
import ChecklistTransport

public struct OwnerInboxTarget: Equatable, Sendable {
    let id: InboxEntry.ID

    public init?(project: String, kind: String, id: String) {
        guard !project.isEmpty, !id.isEmpty, let parsed = InboxEntry.Kind(rawValue: kind) else { return nil }
        self.id = .init(project: project, kind: parsed, id: id)
    }
}
