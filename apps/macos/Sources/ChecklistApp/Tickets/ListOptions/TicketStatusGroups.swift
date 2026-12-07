import ChecklistWatchCore

package struct WatchStatusGroup {
    package let title: String
    package var rows: [WatchRow]
}

package func statusGroups(_ rows: [WatchRow], activeOnly: Bool = false, mergeSections: Bool = false) -> [WatchStatusGroup] {
    var groups: [WatchStatusGroup] = []
    for row in rows where !activeOnly || row.category == "active" {
        let title = statusGroupTitle(row)
        let index = mergeSections ? groups.firstIndex { $0.title == title } : groups.indices.last
        if let index, groups[index].title == title { groups[index].rows.append(row) }
        else { groups.append(WatchStatusGroup(title: title, rows: [row])) }
    }
    return groups
}

private func statusGroupTitle(_ row: WatchRow) -> String {
    let draft = row.category == "queued" && row.value["readiness"].string == "draft"
    if row.value["archived"].bool == true { return "Archived · " + (draft ? "Draft" : row.status) }
    if draft { return "Drafts" }
    return row.category == "active" ? "Active" : row.status
}
