import SwiftUI

/// One click on a media alert.
package struct MediaReviewLink: Hashable, Sendable {
    package let take: String
    package let round: String?
    private let activation = UUID()

    package init(take: String, round: String? = nil) { (self.take, self.round) = (take, round) }
}

package extension EnvironmentValues {
    @Entry var mediaReviewLink: MediaReviewLink? = nil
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
