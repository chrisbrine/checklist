import SwiftUI

struct WatchTriageHeader: View {
    let row: WatchRow
    let project: String?
    let visibleCount: Int
    let activeOnly: Bool
    let expanded: Bool
    let toggle: () -> Void

    var body: some View {
        Button(action: toggle) {
            HStack(spacing: Spacing.row) {
                Image(systemName: expanded ? "chevron.down" : "chevron.right")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(Color.checklistSecondaryText).frame(width: 12)
                    .accessibilityHidden(true)
                Image(systemName: ChecklistSymbol.triage)
                    .foregroundStyle(Color.checklistAccentText).accessibilityHidden(true)
                VStack(alignment: .leading, spacing: Spacing.tight) {
                    Text(title).checklistFont(.bodyStrong)
                    Text(facts).checklistFont(.micro).foregroundStyle(Color.checklistSecondaryText)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(.leading, Spacing.control)
            .padding(.vertical, Spacing.small)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(row.title), \(expanded ? "expanded" : "collapsed") Triage")
        .accessibilityValue(facts)
    }

    private var title: String { row.value.text("key").map { "\($0) \(row.title)" } ?? row.title }

    private var facts: String {
        let status = statusCounts(row, activeOnly: activeOnly)
        return [project, row.orchestrator, countLabel, status.isEmpty ? nil : status]
            .compactMap { $0 }.joined(separator: " · ")
    }

    private var countLabel: String {
        let total = row.value["member_count"].integer
        if let total, total == visibleCount { return total == 1 ? "1 ticket" : "\(total) tickets" }
        if let total { return "\(visibleCount) of \(total) tickets shown" }
        return "\(visibleCount) shown"
    }
}

extension View {
    func watchTriageMemberRule() -> some View {
        padding(.leading, Spacing.section)
            .overlay(alignment: .leading) {
                Rectangle().fill(.quaternary).frame(width: 1).padding(.leading, 17).accessibilityHidden(true)
            }
    }
}
