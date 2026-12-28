import ChecklistOwner
import ChecklistTransport
import Foundation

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
