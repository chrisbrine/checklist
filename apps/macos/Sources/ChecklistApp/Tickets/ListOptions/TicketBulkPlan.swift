import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package struct TicketBulkTarget: Codable, Identifiable, Equatable, Sendable {
    package let task: String
    package let key: String
    package let revision: Int64
    package var id: OpaqueID { task.opaqueID }

    package init(task: String, key: String, revision: Int64) throws {
        guard !task.isEmpty, !key.isEmpty, revision > 0 else { throw ClientError.invalidResponse }
        self.task = task
        self.key = key
        self.revision = revision
    }

    package init(_ row: WatchRow, project: String) throws {
        guard row.id.project.opaqueID == project.opaqueID else { throw ClientError.invalidRequest }
        try self.init(task: row.id.id, key: row.value.requiredText("key"), revision: row.value.requiredRevision())
    }

    fileprivate var fields: WatchValue {
        .object(["task_id": .string(task), "expected_revision": .integer(revision)])
    }
}

package enum TicketBulkChange: Codable, Equatable, Sendable {
    case edit(WatchValue)
    case undo(String)

    var method: String {
        switch self {
        case .edit: "task_bulk_edit"
        case .undo: "task_bulk_undo"
        }
    }

    var summary: String {
        guard case .edit(let fields) = self else { return "Undo ticket changes" }
        switch fields["kind"].string {
        case "status": return fields["action"].string?.capitalized ?? "Change ticket status"
        case "archive": return fields["action"].string?.capitalized ?? "Change archive visibility"
        case "tags": return fields["remove"].array.isEmpty ? "Add tags" : "Remove tags"
        case "assignee": return "Change planned assignee"
        case "epic": return "Move to Epic"
        case "triage": return fields["action"].string == "add" ? "Add to Triage" : "Remove from Triage"
        default: return "Change tickets"
        }
    }

    func append(to fields: inout [String: WatchValue]) {
        switch self {
        case .edit(let value): fields["changes"] = value
        case .undo(let original): fields["original_command_id"] = .string(original)
        }
    }
}

package struct TicketBulkPlan: Codable, Sendable {
    package let project: String
    package let targets: [TicketBulkTarget]
    package let change: TicketBulkChange
    fileprivate let admission: UUID

    package init(project: String, targets: [TicketBulkTarget], change: TicketBulkChange) throws {
        guard !project.isEmpty, (1...200).contains(targets.count), Set(targets.map(\.id)).count == targets.count
        else { throw ClientError.invalidRequest }
        self.project = project
        self.targets = targets
        self.change = change
        admission = UUID()
    }

    package func arguments(preview: Bool) -> [String: WatchValue] {
        var fields: [String: WatchValue] = ["tasks": .array(targets.map(\.fields)), "preview": .boolean(preview)]
        change.append(to: &fields)
        return fields
    }

    package func restricting(to preview: TicketBulkPreview) throws -> Self {
        guard preview.planID == admission else { throw ClientError.stale }
        let eligible = Set(preview.rows.filter(\.eligible).map(\.id))
        return try .init(project: project, targets: targets.filter { eligible.contains($0.id) }, change: change)
    }

    package func action(preview: Bool) throws -> OwnerAction {
        let subject = preview ? UUID().uuidString : admission.uuidString
        return try OwnerAction(change.method, project: project, subject: subject, fields: arguments(preview: preview)) {}
    }

    func validate(_ result: WatchValue, command: String, preview: Bool) throws -> [TicketBulkRowResult] {
        guard result["project_id"].string.opaqueID == project.opaqueID,
              result["command_id"].string.opaqueID == command.opaqueID,
              result["kind"].string == change.method, result["preview"].bool == preview
        else { throw ClientError.invalidResponse }
        let rows = try result.requireArray("rows").map(TicketBulkRowResult.init)
        guard rows.count == targets.count, Set(rows.map(\.id)) == Set(targets.map(\.id)),
              result["affected_count"].integer == Int64(rows.filter(\.eligible).count)
        else { throw ClientError.invalidResponse }
        let expected = Dictionary(uniqueKeysWithValues: targets.map { ($0.id, $0.revision) })
        guard rows.allSatisfy({ $0.matches(revision: expected[$0.id], preview: preview) })
        else { throw ClientError.invalidResponse }
        return rows
    }
}

package struct TicketBulkRowResult: Identifiable, Sendable {
    package let id: OpaqueID
    package let key: String?
    package let eligible: Bool
    package let reason: String?
    let revision: Int64?
    let afterRevision: Int64?

    init(_ value: WatchValue) throws {
        id = try value.requiredText("task_id").opaqueID
        key = value["key"].string
        guard let allowed = value["eligible"].bool else { throw ClientError.invalidResponse }
        eligible = allowed
        reason = value.text("reason")
        revision = value["current_revision"].integer
        afterRevision = value["after_revision"].integer
    }

    func matches(revision expected: Int64?, preview: Bool) -> Bool {
        if !eligible { return preview && afterRevision == nil }
        guard let expected, revision == expected else { return false }
        if preview { return afterRevision == nil }
        return afterRevision.map { $0 >= expected } == true
    }
}

package struct TicketBulkPreview {
    package let rows: [TicketBulkRowResult]
    fileprivate let planID: UUID

    package init(_ result: WatchValue, command: String, plan: TicketBulkPlan) throws {
        rows = try plan.validate(result, command: command, preview: true)
        planID = plan.admission
    }

    package var eligible: Int { rows.filter(\.eligible).count }
    package var blocked: [TicketBulkRowResult] { rows.filter { !$0.eligible } }
}

package struct TicketBulkReceipt: Codable, Equatable, Sendable {
    package let command: String
    package let project: String
    package let targets: [TicketBulkTarget]
    package let isUndo: Bool

    package init(_ result: WatchValue, command: String, plan: TicketBulkPlan) throws {
        let rows = try plan.validate(result, command: command, preview: false)
        let keys = Dictionary(uniqueKeysWithValues: plan.targets.map { ($0.id, $0.key) })
        targets = try rows.map { row in
            guard let revision = row.afterRevision, let key = keys[row.id] else { throw ClientError.invalidResponse }
            return try TicketBulkTarget(task: row.id.rawValue, key: key, revision: revision)
        }
        project = plan.project
        self.command = command
        if case .undo = plan.change { isUndo = true }
        else { isUndo = false }
    }
}
