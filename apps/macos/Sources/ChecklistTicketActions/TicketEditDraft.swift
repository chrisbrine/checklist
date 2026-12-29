import ChecklistOwner
import ChecklistTransport
import Foundation

package enum TicketPriority: String, CaseIterable, Codable, Identifiable, Sendable {
    case none, low, normal, high, urgent

    package var id: Self { self }
}

package struct TicketCriterion: Identifiable, Codable, Equatable, Sendable {
    package let id: UUID
    private let original: WatchValue
    package var text: String

    package init(_ original: WatchValue = .null) {
        id = UUID()
        self.original = original
        text = original.text("text") ?? original.string ?? ""
    }

    var initialText: String { original.text("text") ?? original.string ?? "" }

    package var value: WatchValue {
        guard text.opaqueID != initialText.opaqueID || original == .null else { return original }
        var fields = original.fields
        if fields["id"]?.textValue == nil { fields["id"] = .string(id.uuidString.lowercased()) }
        fields["text"] = .string(text)
        return .object(fields)
    }
}

package struct TicketEditSnapshot: Codable, Equatable, Sendable {
    package var title: String
    package var brief: String
    package var priority: TicketPriority
    package var acceptance: [TicketCriterion]
    package var tags: [String]

    package init(_ value: WatchValue) {
        title = value["title"].string ?? ""
        brief = value["brief"].string ?? ""
        priority = value["priority"].string.flatMap(TicketPriority.init(rawValue:)) ?? .normal
        acceptance = value["acceptance"].array.map(TicketCriterion.init)
        tags = value["tag_ids"].array.compactMap(\.string)
    }

    package var fields: [String: WatchValue] {
        ["title": .string(title), "brief": .string(brief), "priority": .string(priority.rawValue),
         "acceptance": .array(acceptance.map(\.value)), "tag_ids": .array(tags.map(WatchValue.string))]
    }

    package var valid: Bool {
        !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && title.utf8.count <= 2000
            && brief.utf8.count <= 65_536 && tags.count <= 200 && acceptance.count <= 100
            && acceptance.allSatisfy { !$0.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && $0.text.count <= 2000 }
    }
}

package struct TicketEditDraft: Codable, Equatable, Sendable {
    package let revision: TicketRevision
    package let original: TicketEditSnapshot
    package var content: TicketEditSnapshot

    package init(_ target: TicketActionTarget) throws {
        guard let revision = target.revision else { throw TicketActionIssue.revisionRequired }
        self.revision = revision
        original = TicketEditSnapshot(target.record)
        content = original
    }

    package var patch: [String: WatchValue] {
        let initial = original.fields
        return content.fields.filter { initial[$0.key] != $0.value }
    }

    package func command() throws -> TicketMutation {
        guard content.valid, !patch.isEmpty else { throw TicketActionIssue.invalidDraft }
        let known = Set(original.tags.map(\.opaqueID))
        let inserted = content.tags.filter { !known.contains($0.opaqueID) }
        return TicketMutation(method: .edit, form: .edit, revision: revision, fields: ["patch": .object(patch)],
                              basis: inserted.isEmpty ? .none : .tags(inserted))
    }

    package func rebased(on target: TicketActionTarget) throws -> Self {
        guard target.id == revision.id else { throw TicketActionIssue.stale }
        var rebased = try Self(target)
        rebased.content.keepChanges(content, from: original)
        return rebased
    }
}

private extension TicketEditSnapshot {
    mutating func keepChanges(_ edited: Self, from initial: Self) {
        if edited.title.opaqueID != initial.title.opaqueID { title = edited.title }
        if edited.brief.opaqueID != initial.brief.opaqueID { brief = edited.brief }
        if edited.priority != initial.priority { priority = edited.priority }
        if edited.acceptance.map(\.value) != initial.acceptance.map(\.value) { acceptance = edited.acceptance }
        if edited.tags.map(\.opaqueID) != initial.tags.map(\.opaqueID) { tags = edited.tags }
    }
}
