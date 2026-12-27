import ChecklistOwner
import ChecklistStyle
import SwiftUI

package enum MediaIntakeInput: String, CaseIterable, Identifiable {
    case lines = "Pasted lines", tsv = "TSV", files = "Finder files"
    package var id: String { rawValue }

    package func mapping(declared: [String], filenames: Bool) -> WatchValue {
        let items: [WatchValue]
        switch self {
        case .lines: items = []
        case .tsv:
            items = declared.map { assignment($0, from: ["kind": .string("column"), "column_id": .string($0)]) }
        case .files:
            let fields = ["character", "animation_label", "direction"]
            items = filenames ? fields.enumerated().compactMap { index, field in
                guard declared.contains(field) else { return nil }
                return assignment(field, from: ["kind": .string("stem_token"), "delimiter": .string("__"),
                                                "index": .integer(Int64(index))])
            } : []
        }
        let name = switch self { case .files: "selected_files"; case .tsv: "tsv"; case .lines: "explicit_metadata" }
        return .object(["input": .string(name), "assignments": .array(items)])
    }

    private func assignment(_ field: String, from source: [String: WatchValue]) -> WatchValue {
        .object(["field_id": .string(field), "source": .object(source)])
    }
}

struct MediaIntakeRowEditor: View {
    let row: MediaRow
    let editable: Bool
    let slots: [WatchValue]
    let apply: (WatchValue) -> Void

    @State private var slot = ""
    @State private var group = ""

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(row.record.text("title", "source_name", "name") ?? "Intake row").checklistFont(.bodyStrong)
            Text(detail).checklistFont(.caption).foregroundStyle(.secondary)
            if let error = row.record["capture_error"].text("message", "code") {
                Text(error).checklistFont(.caption)
            }
            if editable, row.record["capture_state"].string != "committed" {
                options
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .checklistCard(padding: Spacing.small)
        .onAppear {
            slot = row.record["slot_id"].string ?? ""
            group = row.record["group_id"].string ?? ""
        }
    }

    private var detail: String {
        [row.record.text("status"), row.record.text("disposition"), row.record.text("capture_state")]
            .compactMap { $0.map(mediaTitle) }.joined(separator: " · ")
    }

    private var options: some View {
        HStack {
            Picker("Slot", selection: $slot) {
                Text("Choose slot").tag("")
                ForEach(slots.compactMap { try? MediaRow($0) }) { slot in
                    Text(slot.record.text("label") ?? slot.id).tag(slot.id)
                }
            }
            TextField("Group", text: $group)
            Button("Include") { submit("include") }
            Button("Skip") { submit("skip") }
        }
    }

    private func submit(_ disposition: String) {
        var fields: [String: WatchValue] = ["row_id": .string(row.id), "disposition": .string(disposition)]
        if disposition == "include" {
            if !slot.isEmpty { fields["slot_id"] = .string(slot) }
            if !group.isEmpty { fields["group_id"] = .string(group) }
        }
        apply(.object(fields))
    }
}
