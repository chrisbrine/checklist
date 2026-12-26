import SwiftUI

/// One click on a media alert.
package struct MediaReviewLink: Equatable, Sendable {
    package let take: String
    package let round: String?
    private let activation = UUID()

    package init(take: String, round: String? = nil) { (self.take, self.round) = (take, round) }
}

package struct CurrentMediaTake: PreferenceKey {
    package static var defaultValue: String? { nil }
    package static func reduce(value: inout String?, nextValue: () -> String?) { value = nextValue() ?? value }
}

/// Keep the ticket form and its receipt recovery controls on the same target.
package struct MediaLinkPending: PreferenceKey {
    package static var defaultValue: Bool { false }
    package static func reduce(value: inout Bool, nextValue: () -> Bool) { value = value || nextValue() }
}

package extension EnvironmentValues {
    @Entry var mediaReviewLink: MediaReviewLink? = nil
    /// The controls above a round. The card page scrolls them away with its cards.
    @Entry var mediaHeader = AnyView(EmptyView())
    /// Set on the simple page of still pictures, until the owner asks for the options.
    @Entry var hidesMediaPickers = false
    /// The round on the screen, also when the owner chose it.
    @Entry var mediaRound: String? = nil
}

/// The pickers above a round. They can go away, and the errors beside them stay.
package struct MediaPickers<Content: View>: View {
    @Environment(\.hidesMediaPickers) private var isHidden
    private let content: () -> Content
    @Environment(\.mediaRound) private var round
    private let next: (String?) -> (() -> Void)?

    /// `next` opens the review that waits after the given one. The simple page offers it in place of the pickers.
    package init(next: @escaping (String?) -> (() -> Void)? = { _ in nil }, @ViewBuilder content: @escaping () -> Content) { (self.next, self.content) = (next, content) }

    package var body: some View {
        if !isHidden { content() } else if let next = next(round) { Button("Next review", action: next).buttonStyle(.link) }
    }
}

/// Says under Options that a filter is on, because some filters have no control there. The simple page itself shows every item.
package struct MediaFilteredNotice: View {
    private let showAll: () -> Void

    package init(showAll: @escaping () -> Void) { self.showAll = showAll }

    package var body: some View {
        HStack {
            Text("A filter is on.").foregroundStyle(.secondary)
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

package enum MediaRoundSheet: String, CaseIterable, Identifiable, Sendable {
    case item = "new_item", link = "link_ticket", linkItem = "link_item_ticket", intake, publication = "publish"
    case bulk = "group_decisions", cancel, close, group, archive, send = "send_result", rework, successor, delete
    case context = "review_context"

    /// States offered by the shared Options menu. The native form checks the
    /// latest owner header again before presenting the corresponding controls.
    package func permits(_ state: String) -> Bool {
        switch self {
        case .item, .intake, .publication: state == "draft"
        case .link, .linkItem, .cancel: ["open", "draft"].contains(state)
        case .bulk, .rework, .context, .send, .close: state == "open"
        case .successor: ["open", "closed"].contains(state)
        case .archive: ["closed", "canceled"].contains(state)
        case .delete: ["closed", "canceled", "archived"].contains(state)
        case .group: false
        }
    }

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
