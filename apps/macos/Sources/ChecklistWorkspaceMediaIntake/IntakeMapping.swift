import ChecklistTransport
import Foundation

/// A single unresolved edit per plan follows its row, including across pages.
/// The local slot and row identifiers never enter the display's field values.
private struct IntakeMapping: Codable {
    let row: String
    let slot: String?
    let group: String
}

extension IntakeState {
    func draftBytes() throws -> Data? {
        guard section == .plan else { return try JSONEncoder().encode(fields) }
        guard mappingChanged else { return nil }
        let edit = try IntakeMapping(row: row.requiredText("id"), slot: slot, group: fields["group"] ?? "")
        return try JSONEncoder().encode(edit)
    }

    mutating func resumeMapping(_ data: Data) throws {
        let edit = try JSONDecoder().decode(IntakeMapping.self, from: data)
        guard let plan, plan.editable, let index = plan.rows.firstIndex(where: { $0["id"].string.opaqueID == edit.row.opaqueID }),
              plan.rows[index]["capture_state"].string != "committed" else { throw WatchIssue.changed }
        if let slot = edit.slot { _ = try slots.exact(slot) }
        offset = index / Self.pageSize * Self.pageSize
        selectRow(plan.rows[index])
        slot = edit.slot
        fields["group"] = edit.group
    }
}

struct IntakeCaptureScope {
    let type: WatchValue
    let header: [String: WatchValue]

    init(_ state: IntakeState) {
        type = state.type
        var fields = state.round.fields
        // Capture updates the intake projection and, on review-in-draft types,
        // the ready-set commitment. The round's own revision and context stay fixed.
        fields.removeValue(forKey: "intakes")
        if state.round["type_revision"]["schema"]["layout"]["review_in_draft"].bool == true {
            fields.removeValue(forKey: "observed_context_token")
        }
        header = fields
    }

    func matches(_ state: IntakeState) -> Bool {
        type == state.type && header == Self(state).header
    }
}
