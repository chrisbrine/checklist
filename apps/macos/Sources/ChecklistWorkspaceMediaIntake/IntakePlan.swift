import ChecklistMedia
import ChecklistOwner
import ChecklistTransport
import Foundation

/// Fetch each cursor once. Bind the complete set to one plan and to the same
/// original rows. A skipped or committed row can never become a capture input.
struct IntakePlan {
    let id: String
    let record: WatchValue
    let rows: [WatchValue]
    let remaining: [WatchValue]
    let skipped: Int

    static func read(_ id: String, round: String, api: MediaClient) async throws -> Self {
        var cursor: String?
        var seen = Set<OpaqueID>()
        var first = WatchValue.null
        var rows: [WatchValue] = []
        var remaining: [WatchValue] = []
        var skipped = 0
        repeat {
            try Task.checkCancellation()
            var fields = ["intake_id": WatchValue.string(id)]
            fields["cursor"] = cursor.map(WatchValue.string)
            let page = try await api.query("media_intake_get", fields)
            if first == .null { first = page }
            try validate(page, against: first, id: id, round: round, project: api.project)
            let part = try page.requireArray("rows")
            guard part.allSatisfy({ $0["intake_id"] == page["id"] && $0["round_id"] == page["round_id"] })
            else { throw WatchIssue.changed }
            rows += part
            remaining += try page.requireArray("remaining_row_ids")
            skipped += try page.requireArray("skipped_row_ids").count
            cursor = page["next_cursor"].string
            if let cursor, !seen.insert(cursor.opaqueID).inserted || part.isEmpty { throw WatchIssue.changed }
        } while cursor != nil
        guard Int64(rows.count) == first["row_count"].integer else { throw WatchIssue.changed }
        return try Self(id: id, record: first, rows: rows.checked(project: api.project), remaining: remaining, skipped: skipped)
    }

    private static func validate(_ page: WatchValue, against first: WatchValue, id: String, round: String, project: String) throws {
        guard page["project_id"].string.opaqueID == project.opaqueID,
              page["round_id"].string.opaqueID == round.opaqueID, page["id"].string.opaqueID == id.opaqueID,
              page["has_more"].bool == (page["next_cursor"].string != nil),
              page["plan"]["intake_id"] == page["id"], page["plan_id"] == page["plan"]["id"],
              page["plan_id"].string?.isEmpty == false, EvidenceTarget.isDigest(page["plan"]["digest"].string),
              try page.requiredRevision() == first.requiredRevision(),
              page["plan"] == first["plan"], page["confirmed_plan_id"] == first["confirmed_plan_id"]
        else { throw WatchIssue.changed }
        try validateIDs(page)
    }

    private static func validateIDs(_ page: WatchValue) throws {
        var remaining: [WatchValue] = [], skipped: [WatchValue] = [], committed: [WatchValue] = []
        for row in try page.requireArray("rows") {
            if row["capture_state"].string == "committed" { committed.append(row["id"]) }
            else if row["disposition"].string == "include" { remaining.append(row["id"]) }
            else if row["disposition"].string == "skip" { skipped.append(row["id"]) }
        }
        guard page["remaining_row_ids"] == .array(remaining), page["skipped_row_ids"] == .array(skipped),
              page["committed_row_ids"] == .array(committed) else { throw WatchIssue.changed }
    }

    var frozen: Bool { record["confirmed_plan_id"] != .null && record["confirmed_plan_id"] == record["plan_id"] }
    var finished: Bool { record["state"].string == "captured" || (frozen && remaining.isEmpty) }
    var editable: Bool { record["state"].string != "captured" }
    var unresolved: Bool { rows.contains { $0["disposition"].string == "unresolved" } }

    func checkProgress(from previous: Self) throws {
        guard id.opaqueID == previous.id.opaqueID, record["plan"] == previous.record["plan"], skipped == previous.skipped,
              try record.requiredRevision() > previous.record.requiredRevision() else { throw WatchIssue.changed }
    }

    func resolution(_ state: IntakeState, include: Bool) throws -> WatchValue {
        let row = try rows.exact(state.row.requiredText("id"))
        guard editable, row == state.row, row["capture_state"].string != "committed" else { throw WatchIssue.changed }
        var change = ["row_id": row["id"], "disposition": WatchValue.string(include ? "include" : "skip")]
        if include {
            guard let slot = state.slot else { throw IntakeProblem("Choose a slot before including this row.") }
            change["slot_id"] = try state.slots.exact(slot)["id"]
            let group = (state.fields["group"] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            change["group_id"] = group.isEmpty ? row["id"] : .string(group)
        }
        return .array([.object(change)])
    }
}

struct IntakeProblem: Error {
    let message: String
    init(_ message: String) { self.message = message }
}
