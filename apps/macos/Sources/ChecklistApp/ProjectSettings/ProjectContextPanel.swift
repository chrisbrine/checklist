import ChecklistOwner
import ChecklistTransport
import Foundation

package struct ProjectContextDraft {
    package var brief: String
    package var decisions: [ProjectDecisionDraft]

    package init(_ project: WatchValue) {
        brief = project["brief"].string ?? ""
        decisions = project["pinned_decisions"].array.map(ProjectDecisionDraft.init)
    }

    package func command(from observed: Self, basis: ProjectRevision) -> ProjectCommand? {
        var fields: [String: WatchValue] = [:]
        if brief != observed.brief {
            guard brief.utf8.count <= 65_536 else { return nil }
            fields["brief"] = .string(brief)
        }
        let pins = decisions.map(\.wire)
        if pins != observed.decisions.map(\.wire) {
            guard decisions.count <= 25, decisions.allSatisfy(\.valid) else { return nil }
            fields["pinned_decisions"] = .array(pins)
        }
        guard !fields.isEmpty else { return nil }
        return .bound("project_settings_save", basis, fields)
    }
}

extension ProjectStep {
    static func saveContext(_ command: ProjectCommand, through channel: ProjectSettingsClient) async throws -> Self {
        do { return try await send(command, through: channel) }
        catch ClientError.refused(_, "CONTEXT_CHANGE_UNAVAILABLE") { return .finished(.null) }
        catch let error as ClientError where error.isUnavailableProjection { return .finished(.null) }
    }
}

package struct ProjectDecisionDraft: Identifiable {
    package let id = UUID()
    private let recordID: String?
    private let tagIDs: [WatchValue]
    private let originalKinds: [WatchValue]
    package var body: String
    package var title: String
    package var kinds: Set<String>

    package init(_ row: WatchValue) {
        recordID = row["id"].string
        tagIDs = row["tag_ids"].array
        originalKinds = row["task_kinds"].array
        body = row["body"].string ?? row.string ?? ""
        title = row["title"].string ?? ""
        kinds = Set(originalKinds.compactMap(\.string))
    }

    package var valid: Bool {
        !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
            body.utf8.count <= 4000 && title.utf8.count <= 200
    }

    package var wire: WatchValue {
        let kindsInOrder = kinds == Set(originalKinds.compactMap(\.string))
            ? originalKinds : projectTicketKinds.filter(kinds.contains).map(WatchValue.string)
        var fields: [String: WatchValue] = [
            "body": .string(body), "tag_ids": .array(tagIDs),
            "task_kinds": .array(kindsInOrder)
        ]
        if let recordID { fields["id"] = .string(recordID) }
        if !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { fields["title"] = .string(title) }
        return .object(fields)
    }
}
