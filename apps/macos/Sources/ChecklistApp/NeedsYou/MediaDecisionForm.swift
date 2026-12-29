import ChecklistStyle
import Foundation

extension MediaReview {
    /// The server refuses a longer decision note or context reason.
    static let textLimit = 4_000
    static let noteRequired = ["changes_requested", "excluded"]

    /// The dispositions that the server offers for this item and this app can sign.
    package var dispositions: [String] {
        item["owner_dispositions"].array.compactMap(\.string)
            .filter(["accepted", "changes_requested", "needs_look", "excluded"].contains)
    }

    /// The candidates with the names that their pictures have, in the order of the pictures.
    package var choices: [(id: String, name: String)] {
        zip(candidates, MediaPieces(evidence, item: item, schema: round["type_revision"]["schema"]).names).map { ($0, $1) }.sorted { $0.name < $1.name }
    }

    /// The candidate that an approval signs.
    func approved(_ winner: String?) -> String? {
        let chosen = winner ?? (candidates.count == 1 ? candidates[0] : nil)
        return candidates.first { $0.opaqueID == chosen.opaqueID }
    }
}

/// The one thing that still blocks a media action, in the order the owner meets it.
/// `MediaReview.decision` refuses exactly the choices that have a step here.
package enum MediaDecisionStep {
    package static func inspection(_ review: MediaReview, inspected: Set<MediaOriginal>) -> String? {
        if review.evidence.isEmpty { return "This item has no original to inspect, so it cannot be decided." }
        if review.hasUnversionedOriginal { return ownerIssue(MediaInspectionIssue.heldVersionMissing) }
        let left = review.evidence.filter { !inspected.contains($0) }
        guard !left.isEmpty else { return nil }
        return "Open each original above first: \(left.map(\.name).joined(separator: ", "))."
    }

    package static func decision(_ review: MediaReview, inspected: Set<MediaOriginal>, choice: MediaDecisionConfirmation) -> String? {
        any(review, inspected: inspected) ?? disposition(choice, for: review) ?? note(choice.note, for: choice.disposition)
    }

    /// What blocks every choice.
    static func any(_ review: MediaReview, inspected: Set<MediaOriginal>) -> String? {
        if review.state != "open" { return "This round is not open for decisions." }
        if review.hasContextAttention { return "The round’s context changed. An agent must update the round first." }
        return inspection(review, inspected: inspected)
    }

    private static func disposition(_ choice: MediaDecisionConfirmation, for review: MediaReview) -> String? {
        if choice.disposition.isEmpty { return "Choose a disposition." }
        if !review.dispositions.contains(choice.disposition) {
            return "This item does not allow “\(title(choice.disposition))”."
        }
        guard choice.disposition == "accepted", review.approved(choice.winner) == nil else { return nil }
        if review.candidates.isEmpty { return "This item has no candidate to approve. Choose another disposition." }
        return "Choose the approved candidate."
    }

    package static func note(_ text: String, for disposition: String) -> String? {
        self.text(text, name: "decision note", required: MediaReview.noteRequired.contains(disposition))
    }

    package static func reason(_ text: String) -> String? { self.text(text, name: "reason", required: true) }

    /// The server allows a longer direction than a note.
    package static func direction(_ text: String) -> String? { self.text(text, name: "direction", required: true, limit: 16_000) }

    private static func text(_ text: String, name: String, required: Bool, limit: Int = MediaReview.textLimit) -> String? {
        let count = text.trimmingCharacters(in: .whitespacesAndNewlines).unicodeScalars.count
        if count == 0 { return required ? "Add a \(name)." : nil }
        guard count > limit else { return nil }
        return "Shorten the \(name) to \(limit.formatted()) characters. It has \(count.formatted())."
    }

    package static func title(_ disposition: String) -> String { disposition == "accepted" ? "Approve" : label(disposition) }
}
