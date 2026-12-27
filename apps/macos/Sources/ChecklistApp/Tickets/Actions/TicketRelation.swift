import ChecklistOwner
import ChecklistTransport
import Foundation

package enum TicketRelationKind: String, CaseIterable, Identifiable, Sendable {
    case dependency = "depends_on"
    case related = "related_to"
    case parent = "parent_child"
    case duplicate = "duplicate_of"
    case followUp = "follow_up_of"

    package var id: Self { self }

    package func label(outgoing: Bool) -> String {
        switch self {
        case .dependency: outgoing ? "Depends on" : "Prerequisite for"
        case .related: "Related to"
        case .parent: outgoing ? "Parent of" : "Child of"
        case .duplicate: outgoing ? "Duplicate of" : "Canonical for"
        case .followUp: outgoing ? "Follow-up to" : "Followed up by"
        }
    }

    package func link(from source: TicketActionTarget, to target: WatchID, required: Bool) throws -> TicketMutation {
        guard let revision = source.revision else { throw TicketActionIssue.revisionRequired }
        guard target != source.id, target.project.opaqueID == source.id.project.opaqueID, !target.id.isEmpty else {
            throw TicketActionIssue.unavailableSelection
        }
        guard self != .duplicate || !source.locked else { throw TicketActionIssue.actionLocked }
        var fields: [String: WatchValue] = [
            "action": .string("add"), "relation": .string(rawValue), "target_task_id": .string(target.id),
        ]
        if self == .dependency { fields["required"] = .boolean(required) }
        return TicketMutation(method: .relation, form: .other, revision: revision, fields: fields, basis: .ticket(target.id))
    }
}

package struct TicketRelation: Identifiable, Sendable, Equatable {
    package let selector: String
    package let source: WatchID
    package let target: WatchID?
    package let kind: TicketRelationKind
    package let outgoing: Bool
    package let required: Bool
    package let reference: String?

    package var id: OpaqueID { selector.opaqueID }
    package var other: WatchID? { outgoing ? target : source }

    package init?(_ value: WatchValue, visible: WatchID) {
        guard value["project_id"].string.opaqueID == visible.project.opaqueID, value["state"].string != "removed",
              let id = value["id"].textValue, let sourceID = value["source_task_id"].textValue,
              let wireKind = value["relation"].string, let kind = TicketRelationKind(rawValue: wireKind) else { return nil }
        let source = WatchID(visible.project, sourceID)
        let target = value["target_task_id"].textValue.map { WatchID(visible.project, $0) }
        guard source == visible || target == visible else { return nil }
        self.source = source
        self.target = target
        self.kind = kind
        selector = id
        outgoing = source == visible
        required = value["required"].bool != false
        reference = value.text("target_key", "target_legacy_ref", "original_target_task_id")
    }

    package func removal(source revision: TicketRevision) throws -> TicketMutation {
        guard revision.id == source else { throw TicketActionIssue.unavailableSelection }
        return TicketMutation(method: .relation, form: .other, revision: revision,
                              fields: ["action": .string("remove"), "relation_id": .string(selector)])
    }
}

struct TicketRelationRemoval: Sendable {
    let relation: TicketRelation
    let revision: TicketRevision
}
