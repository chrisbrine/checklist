import SwiftUI

struct WatchEpicRow: View {
    let row: WatchRow
    var showsFullBrief = false

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            HStack(alignment: .firstTextBaseline, spacing: Spacing.small) {
                Image(systemName: ChecklistSymbol.epics).foregroundStyle(Color.checklistAccentText)
                    .accessibilityHidden(true)
                Text([row.value.text("key"), row.title].compactMap { $0 }.joined(separator: " "))
                    .checklistFont(showsFullBrief ? .title : .sectionTitle)
                    .foregroundStyle(Color.primary).lineLimit(showsFullBrief ? nil : 2)
                    .accessibilityAddTraits(showsFullBrief ? .isHeader : [])
                Spacer()
                if !showsFullBrief {
                    Image(systemName: "chevron.right").checklistFont(.micro).accessibilityHidden(true)
                }
            }
            if let brief = row.value.text("brief", "summary", "description") {
                if showsFullBrief { WatchRichText(text: brief, role: .body).foregroundStyle(Color.primary) }
                else { Text(brief).checklistFont(.callout).lineLimit(2) }
            }
            if let total = row.value["ticket_count"].integer, total > 0,
               let done = row.value["completed_count"].integer, (0...total).contains(done) {
                ProgressView(value: Double(done), total: Double(total))
                    .accessibilityHidden(true)
            }
            Text(epicCount(row)).checklistFont(.micro)
            if row.value["archived"].bool == true {
                Label("Archived", systemImage: ChecklistSymbol.archived).checklistFont(.caption)
            }
        }
        .foregroundStyle(Color.checklistSecondaryText)
        .padding(Spacing.group)
        .frame(maxWidth: .infinity, alignment: .leading)
        .checklistCard()
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

func epicCount(_ epic: WatchRow) -> String {
    let count = epic.value["ticket_count"].integer ?? epic.value["member_count"].integer
        ?? Int64(epic.value["task_ids"].array.count)
    if let done = epic.value["completed_count"].integer, count >= 0, (0...count).contains(done) {
        return "\(done) of \(count) tickets done"
    }
    return count == 1 ? "1 ticket" : "\(count) tickets"
}
