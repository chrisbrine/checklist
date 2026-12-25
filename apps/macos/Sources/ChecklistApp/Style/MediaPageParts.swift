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

    package init(@ViewBuilder content: @escaping () -> Content) { self.content = content }

    package var body: some View { if !isHidden { content() } }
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
