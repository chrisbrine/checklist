import SwiftUI

/// The number of records that wait for the owner. Zero shows nothing.
package struct WaitingCount: View {
    private let count: Int

    package init(_ count: Int) { self.count = count }

    package var body: some View {
        if count > 0 {
            Text(count.formatted()).checklistFont(.captionStrong)
                .foregroundStyle(.white)
                .padding(.horizontal, Spacing.compact)
                .padding(.vertical, Spacing.tight)
                .background(.orange, in: Capsule())
        }
    }
}

/// One tab of a project, with the number of records that wait for the owner there.
package struct WorkspaceTabButton: View {
    private let title: String
    private let selected: Bool
    private let waiting: (count: Int, summary: String)?
    private let action: () -> Void

    package init(_ title: String, selected: Bool, waiting: (count: Int, summary: String)? = nil,
                 action: @escaping () -> Void) {
        self.title = title
        self.selected = selected
        self.waiting = waiting
        self.action = action
    }

    package var body: some View {
        Button(action: action) {
            HStack(spacing: Spacing.compact) {
                Text(title).checklistFont(.bodyStrong)
                    .foregroundStyle(selected ? Color.checklistAccentText : Color.checklistSecondaryText)
                // The tab keeps its height when the count appears.
                WaitingCount(waiting?.count ?? 0).padding(.vertical, -Spacing.tight).accessibilityHidden(true)
            }
            .padding(.horizontal, Spacing.group)
            .padding(.vertical, Spacing.control)
            .overlay(alignment: .bottom) {
                if selected { Rectangle().fill(Color.checklistAccent).frame(height: 2) }
            }
        }
        .buttonStyle(.plain)
        .help(waiting?.summary ?? "")
        .accessibilityLabel(title)
        .accessibilityValue(waiting?.summary ?? "")
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier("projectTab-\(title)")
    }
}
