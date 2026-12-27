import ChecklistOwner
import ChecklistTransport
import Foundation

package struct GroupCommandTarget: Codable, Equatable, Sendable {
    let kind: ChecklistGroupKind
    let resourceID: String?

    var subject: String {
        let target = kind.rawValue + ":" + (resourceID ?? "new")
        return Data(target.utf8).ownerDigest
    }
}

package struct GroupCommand: Codable, Equatable, Sendable {
    let method: String
    let target: GroupCommandTarget
    let fields: [String: WatchValue]
    let revisions: [GroupRevision]

    func action(using gateway: GroupGateway) throws -> OwnerAction {
        try OwnerAction(method, project: gateway.project, subject: target.subject, fields: fields) {
            if revisions.isEmpty { try await gateway.requireWritableProject() }
            else { try await gateway.verify(revisions) }
        }
    }

    func committedGroup(_ data: WatchValue, project: String) throws -> GroupRecord {
        let group = method == "triage_transition" ? data["triage"] : data
        let id = try group.requiredText("id")
        guard target.resourceID.map({ $0.opaqueID == id.opaqueID }) != false else {
            throw ClientError.invalidResponse
        }
        return try GroupRecord(kind: target.kind, id: WatchID(project, id), value: group)
    }

    static func create(_ kind: ChecklistGroupKind, content: GroupTextDraft) throws -> Self {
        let target = GroupCommandTarget(kind: kind, resourceID: nil)
        return try Self(method: kind.rawValue + "_create", target: target, fields: content.fields(for: kind), revisions: [])
    }

    static func edit(_ group: GroupRecord, content: GroupTextDraft) throws -> Self {
        try bound(group, method: group.kind.rawValue + "_edit", fields: content.fields(for: group.kind))
    }

    static func archive(_ group: GroupRecord) throws -> Self {
        guard group.archived || !group.orchestrated else { throw ClientError.invalidRequest }
        return bound(group, method: group.kind.rawValue + "_edit", fields: ["archived": .boolean(!group.archived)])
    }

    static func finish(_ group: GroupRecord, reason: String) throws -> Self {
        let reason = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        guard group.kind == .triage, !group.archived, group.orchestrated,
              (1...4000).contains(reason.utf8.count) else { throw ClientError.invalidRequest }
        return bound(group, method: "triage_orchestrate", fields: ["action": .string("finish"), "reason": .string(reason)])
    }

    static func bound(
        _ group: GroupRecord, method: String, fields: [String: WatchValue], also verify: [GroupRevision] = []
    ) -> Self {
        let target = GroupCommandTarget(kind: group.kind, resourceID: group.id.id)
        var arguments = fields
        arguments[group.kind.selector] = .string(group.id.id)
        arguments["expected_revision"] = .integer(group.revision)
        return Self(method: method, target: target, fields: arguments, revisions: [group.revisionBasis] + verify)
    }
}

package struct GroupTextDraft: Codable, Equatable, Sendable {
    var name = ""
    var brief = ""
    var basedOnRevision: Int64?

    var trimmedName: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }
    var isValid: Bool { (1...200).contains(trimmedName.utf8.count) && brief.utf8.count <= 65_536 }

    func fields(for kind: ChecklistGroupKind) throws -> [String: WatchValue] {
        guard isValid else { throw ClientError.invalidRequest }
        return ["name": .string(trimmedName), kind.briefField: .string(brief)]
    }
}
