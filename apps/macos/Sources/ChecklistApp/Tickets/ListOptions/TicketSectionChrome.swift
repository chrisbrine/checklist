import ChecklistStyle
import SwiftUI

package struct WatchTriageCountChips: View {
    let counts: [WatchStatusCount]

    package init(counts: [WatchStatusCount]) { self.counts = counts }

    package var body: some View {
        WatchFlowLayout(horizontalSpacing: Spacing.compact, verticalSpacing: Spacing.tight) {
            ForEach(counts) { item in
                HStack(spacing: Spacing.tight) {
                    Circle()
                        .fill(StatusPillColors.foreground(category: item.category))
                        .frame(width: 5.5, height: 5.5)
                    Text("\(item.name) \(item.count)")
                        .checklistFont(.micro)
                        .foregroundStyle(Color.checklistSecondaryText)
                }
                .padding(.horizontal, Spacing.compact)
                .padding(.vertical, 2)
                .background(
                    StatusPillColors.foreground(category: item.category).opacity(0.08),
                    in: Capsule()
                )
            }
        }
    }
}

package struct WatchTriageStatusHeading: View {
    let group: WatchStatusGroup
    let isFirst: Bool

    package init(group: WatchStatusGroup, isFirst: Bool) {
        self.group = group
        self.isFirst = isFirst
    }

    package var body: some View {
        HStack(spacing: Spacing.compact) {
            Circle()
                .fill(StatusPillColors.foreground(category: group.category))
                .frame(width: 7, height: 7)
                .accessibilityHidden(true)
            Text(group.title)
                .checklistFont(.captionStrong)
                .foregroundStyle(Color.checklistSecondaryText)
            Text("\(group.rows.count)")
                .checklistFont(.micro)
                .foregroundStyle(StatusPillColors.foreground(category: group.category))
                .padding(.horizontal, Spacing.compact)
                .padding(.vertical, 1)
                .background(
                    StatusPillColors.foreground(category: group.category).opacity(0.11),
                    in: Capsule()
                )
            Rectangle()
                .fill(Color.primary.opacity(0.07))
                .frame(height: 1)
                .accessibilityHidden(true)
        }
        .padding(.top, isFirst ? Spacing.small : Spacing.control)
        .padding(.bottom, Spacing.tight)
        .padding(.trailing, Spacing.small)
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(group.title), \(group.rows.count) \(group.rows.count == 1 ? "ticket" : "tickets")")
        .accessibilityAddTraits(.isHeader)
    }
}

package struct WatchSectionHeading: View {
    let title: String
    let category: String?
    let count: Int
    let isFirst: Bool

    package init(title: String, category: String? = nil, count: Int, isFirst: Bool = false) {
        self.title = title
        self.category = category
        self.count = count
        self.isFirst = isFirst
    }

    package var body: some View {
        HStack(spacing: Spacing.small) {
            if let category {
                Circle()
                    .fill(StatusPillColors.foreground(category: category))
                    .frame(width: 8, height: 8)
                    .accessibilityHidden(true)
            }
            Text(title)
                .checklistFont(.bodyStrong)
                .foregroundStyle(Color.primary)
            Text("\(count)")
                .checklistFont(.micro)
                .foregroundStyle(Color.checklistSecondaryText)
                .padding(.horizontal, Spacing.compact)
                .padding(.vertical, 2)
                .background(Color.primary.opacity(0.06), in: Capsule())
            Spacer(minLength: 0)
        }
        .padding(.top, isFirst ? Spacing.small : Spacing.group)
        .padding(.bottom, Spacing.tight)
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(title), \(count) \(count == 1 ? "ticket" : "tickets")")
        .accessibilityAddTraits(.isHeader)
    }
}

package struct WatchTriageMemberEndCap: View {
    package init() {}

    package var body: some View {
        Color.clear
            .frame(height: Spacing.small)
            .overlay(alignment: .topLeading) {
                Capsule()
                    .fill(Color.primary.opacity(0.14))
                    .frame(width: 1.5, height: Spacing.tight)
                    .padding(.leading, 17)
            }
            .padding(.bottom, Spacing.compact)
            .accessibilityHidden(true)
    }
}

package extension View {
    func watchTriageMemberRule(leading: CGFloat = 34) -> some View {
        padding(.leading, leading)
            .overlay(alignment: .leading) {
                Rectangle()
                    .fill(Color.primary.opacity(0.14))
                    .frame(width: 1.5)
                    .padding(.leading, 17)
                    .accessibilityHidden(true)
            }
    }
}
