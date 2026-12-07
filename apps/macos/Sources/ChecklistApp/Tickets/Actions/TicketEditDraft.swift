import ChecklistOwner
import ChecklistTransport
import Foundation

enum TicketPriority: String, CaseIterable, Codable, Identifiable, Sendable {
    case none, low, normal, high, urgent

    var id: Self { self }
}

struct TicketCriterion: Identifiable, Codable, Equatable, Sendable {
    let id: UUID
    private let original: WatchValue
    var text: String

    init(_ original: WatchValue = .null) {
        id = UUID()
        self.original = original
        text = original.text("text") ?? original.string ?? ""
    }

    var initialText: String { original.text("text") ?? original.string ?? "" }

    var value: WatchValue {
        guard text.opaqueID != initialText.opaqueID || original == .null else { return original }
        var fields = original.fields
        if fields["id"]?.textValue == nil { fields["id"] = .string(id.uuidString.lowercased()) }
        fields["text"] = .string(text)
        return .object(fields)
    }
}

struct TicketEditSnapshot: Codable, Equatable, Sendable {
    var title: String
    var brief: String
    var priority: TicketPriority
    var acceptance: [TicketCriterion]
    var tags: [String]

    init(_ value: WatchValue) {
        title = value["title"].string ?? ""
        brief = value["brief"].string ?? ""
        priority = value["priority"].string.flatMap(TicketPriority.init(rawValue:)) ?? .normal
        acceptance = value["acceptance"].array.map(TicketCriterion.init)
        tags = value["tag_ids"].array.compactMap(\.string)
    }

    var fields: [String: WatchValue] {
        ["title": .string(title), "brief": .string(brief), "priority": .string(priority.rawValue),
         "acceptance": .array(acceptance.map(\.value)), "tag_ids": .array(tags.map(WatchValue.string))]
    }

    var valid: Bool {
        !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && title.utf8.count <= 2000
            && brief.utf8.count <= 65_536 && tags.count <= 200 && acceptance.count <= 100
            && acceptance.allSatisfy { !$0.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && $0.text.count <= 2000 }
    }
}

struct TicketEditDraft: Codable, Equatable, Sendable {
    let revision: TicketRevision
    let original: TicketEditSnapshot
    var content: TicketEditSnapshot

    init(_ target: TicketActionTarget) throws {
        guard let revision = target.revision else { throw TicketActionIssue.revisionRequired }
        self.revision = revision
        original = TicketEditSnapshot(target.record)
        content = original
    }

    var patch: [String: WatchValue] {
        let initial = original.fields
        return content.fields.filter { initial[$0.key] != $0.value }
    }

    func command() throws -> TicketMutation {
        guard content.valid, !patch.isEmpty else { throw TicketActionIssue.invalidDraft }
        let known = Set(original.tags.map(\.opaqueID))
        let inserted = content.tags.filter { !known.contains($0.opaqueID) }
        return TicketMutation(method: .edit, form: .edit, revision: revision, fields: ["patch": .object(patch)],
                              basis: inserted.isEmpty ? .none : .tags(inserted))
    }

    func rebased(on target: TicketActionTarget) throws -> Self {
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
