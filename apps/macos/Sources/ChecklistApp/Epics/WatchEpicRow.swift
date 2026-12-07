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
