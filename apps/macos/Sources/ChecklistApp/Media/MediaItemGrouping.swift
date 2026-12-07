import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct MediaItemGroup: Identifiable {
    let id: String
    let title: String
    let rows: [MediaRow]

    static func groups(_ rows: [MediaRow], depth: Int) -> [Self] {
        var order: [String] = []
        var records: [String: [MediaRow]] = [:]
        var titles: [String: String] = [:]
        for row in rows {
            let path = row.record["group_path"].array
            let field = path.indices.contains(depth) ? path[depth] : .null
            let key = mediaJSON(.array([field["field_id"], field["value"]]))
            if records[key] == nil { order.append(key) }
            records[key, default: []].append(row)
            titles[key] = field["value"].display ?? "Unspecified"
        }
        return order.map { .init(id: $0, title: titles[$0] ?? "Unspecified", rows: records[$0] ?? []) }
    }
}

struct MediaGroupedItemRows: View {
    let rows: [MediaRow]
    let options: MediaListOptions
    let content: (MediaRow) -> AnyView

    var body: some View {
        if options.group.isEmpty && options.subgroup.isEmpty {
            ForEach(rows, content: content)
        } else {
            ForEach(MediaItemGroup.groups(rows, depth: 0)) { group in
                Section(group.title) { subsection(group) }
            }
        }
    }

    @ViewBuilder private func subsection(_ group: MediaItemGroup) -> some View {
        if !options.group.isEmpty, !options.subgroup.isEmpty, options.group != options.subgroup {
            ForEach(MediaItemGroup.groups(group.rows, depth: 1)) { subgroup in
                DisclosureGroup(subgroup.title) { ForEach(subgroup.rows, content: content) }
            }
        } else { ForEach(group.rows, content: content) }
    }
}
