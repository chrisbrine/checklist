import SwiftUI

/// One click on a media alert.
package struct MediaReviewLink: Equatable, Sendable {
    package let take: String
    private let activation = UUID()

    package init(take: String) { self.take = take }
}

package extension EnvironmentValues {
    @Entry var mediaReviewLink: MediaReviewLink? = nil
    /// The controls above a round. The card page scrolls them away with its cards.
    @Entry var mediaHeader = AnyView(EmptyView())
    /// Set on the simple page of still pictures, until the owner asks for the options.
    @Entry var hidesMediaPickers = false
}

/// The pickers above a round. They can go away, and the errors beside them stay.
package struct MediaPickers<Content: View>: View {
    @Environment(\.hidesMediaPickers) private var isHidden
    private let content: () -> Content
    private let next: (() -> Void)?

    /// `next` opens another review that waits. The simple page offers it in place of the pickers.
    package init(next: (() -> Void)? = nil, @ViewBuilder content: @escaping () -> Content) { (self.next, self.content) = (next, content) }

    package var body: some View {
        if !isHidden { content() } else if let next { Button("Next review", action: next).buttonStyle(.link) }
    }
}

/// Says that the saved filter leaves items out of the simple page, which shows no filter.
package struct MediaFilteredNotice: View {
    private let showAll: () -> Void

    package init(showAll: @escaping () -> Void) { self.showAll = showAll }

    package var body: some View {
        HStack {
            Text("A filter hides some items.").foregroundStyle(.secondary)
            Button("Show all", action: showAll).buttonStyle(.link)
        }.checklistFont(.caption)
    }
}

package struct MediaRoundAccess {
    package let refresh: UUID?
    package let historyOnly: Bool

    package init(refresh: UUID? = nil, historyOnly: Bool = false) { (self.refresh, self.historyOnly) = (refresh, historyOnly) }

    package var allowsWrites: Bool { !historyOnly }

    package func allows(_ sheet: MediaRoundSheet) -> Bool { allowsWrites || sheet == .group }
}

package enum MediaRoundSheet: String, Identifiable {
    case item, link, intake, publication, bulk, cancel, close, group, archive, send, rework, successor, delete

    package var id: String { rawValue }
}

/// Says that this visit does not use the saved filter.
package struct MediaFilterNotice: View {
    private let restore: () -> Void

    package init(restore: @escaping () -> Void) { self.restore = restore }

    package var body: some View {
        HStack {
            Text("Your saved filter hides the waiting take, so the list shows every item for now. The filter stays saved.")
                .foregroundStyle(.secondary)
            Button("Use saved filter", action: restore).buttonStyle(.link)
        }.checklistFont(.caption)
    }
}

/// The height of all cards of a page together.
package struct MediaCardHeights: PreferenceKey {
    package static let defaultValue: CGFloat = 0
    package static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) { value += nextValue() }
}

/// How the item list shows its items.
package enum MediaListMode: String, CaseIterable, Identifiable {
    case list = "List", cards = "Cards", directions = "Directions"
    package var id: String { rawValue }
}
