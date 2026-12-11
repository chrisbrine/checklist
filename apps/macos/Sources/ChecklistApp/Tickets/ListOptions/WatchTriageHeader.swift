import ChecklistStyle
import ChecklistWatchCore
import SwiftUI

package struct WatchTriageHeaderDisplay: Sendable {
    package let project: String?
    package let visibleCount: Int
    package let activeOnly: Bool
    package let expanded: Bool

    package init(project: String?, visibleCount: Int, activeOnly: Bool, expanded: Bool) {
        self.project = project
        self.visibleCount = visibleCount
        self.activeOnly = activeOnly
        self.expanded = expanded
    }
}

package struct WatchTriageHeader: View {
    let row: WatchRow
    let display: WatchTriageHeaderDisplay
    let toggle: () -> Void

    package init(row: WatchRow, display: WatchTriageHeaderDisplay, toggle: @escaping () -> Void) {
        self.row = row
        self.display = display
        self.toggle = toggle
    }

    package var body: some View {
        Button(action: toggle) {
            HStack(alignment: .center, spacing: Spacing.row) {
                Image(systemName: display.expanded ? "chevron.down" : "chevron.right")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(Color.checklistSecondaryText).frame(width: 12)
                    .accessibilityHidden(true)
                Image(systemName: ChecklistSymbol.triage)
                    .foregroundStyle(Color.checklistAccentText).accessibilityHidden(true)
                headerText
            }
            .padding(.leading, Spacing.control)
            .padding(.vertical, Spacing.small)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(row.title), \(display.expanded ? "expanded" : "collapsed") Triage")
        .accessibilityValue(facts)
    }

    private var headerText: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            titleRow
            Text(metadata)
                .checklistFont(.micro)
                .foregroundStyle(Color.checklistSecondaryText)
                .fixedSize(horizontal: false, vertical: true)
            if !counts.isEmpty {
                WatchTriageCountChips(counts: counts)
                    .padding(.top, 2)
                    .accessibilityHidden(true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var titleRow: some View {
        HStack(alignment: .firstTextBaseline, spacing: Spacing.compact) {
            if let key = row.value.text("key") {
                Text(key)
                    .checklistFont(.captionStrong)
                    .foregroundStyle(Color.checklistAccentText)
            }
            Text(row.title)
                .checklistFont(.bodyStrong)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var counts: [WatchStatusCount] {
        statusCountEntries(row, activeOnly: display.activeOnly)
    }

    private var metadata: String {
        [display.project, row.orchestrator, countLabel].compactMap { $0 }.joined(separator: " · ")
    }

    private var facts: String {
        let status = statusCounts(row, activeOnly: display.activeOnly)
        return [display.project, row.orchestrator, countLabel, status.isEmpty ? nil : status]
            .compactMap { $0 }.joined(separator: " · ")
    }

    private var countLabel: String {
        let total = row.value["member_count"].integer
        if let total, total == display.visibleCount { return total == 1 ? "1 ticket" : "\(total) tickets" }
        if let total { return "\(display.visibleCount) of \(total) tickets shown" }
        return "\(display.visibleCount) shown"
    }
}
