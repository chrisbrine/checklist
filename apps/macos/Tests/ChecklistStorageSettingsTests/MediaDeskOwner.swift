@testable import ChecklistOwner

/// The places where the owner reads and decides one item.
enum MediaDeskView: String, CaseIterable {
    case card, shared, group, closerLook, needsYou
}

/// What a view of an item shows of the owner's note and pick.
struct MediaDeskFace: Equatable {
    var note = "", pick = ""
}

/// What each view of an item has to show, told only by what the owner did there and by the review on the screen.
struct MediaDeskOwner {
    /// What the owner entered last. Nil where nothing of the owner stands, so that a card shows the advice.
    private(set) var note: String?, pick: String?
    private var suggestion: MediaSuggestion?, target = "", answer: Int64?
    /// The advice comes with an answer of the server. After a decision it stays away until the next one.
    private var advises = (note: false, pick: false)

    /// The views show an answer of the server. A new take needs a new pick, and a new suggestion fills in what the owner left blank.
    mutating func sees(_ review: MediaReview) {
        guard review.item["answer"].integer != answer else { return }
        answer = review.item["answer"].integer
        if review.targetID != target { pick = nil }
        if review.suggestion?.id != suggestion?.id || !advises.note, note?.isBlank == true { note = nil }
        if review.suggestion?.id != suggestion?.id || !advises.pick, pick == "" { pick = nil }
        (target, suggestion, advises) = (review.targetID, review.suggestion, (true, true))
    }

    /// Another visit finds what was saved, and nothing blank is.
    mutating func returns() {
        if note?.isBlank == true { note = nil }
        if pick == "" { pick = nil }
        (suggestion, answer) = (nil, nil)
    }

    /// The final reply of a decision arrived. What it signed goes, and anything else stays.
    mutating func signed(_ choice: MediaDecisionConfirmation) {
        if let text = note, text.trimmed == choice.note.trimmed { (note, advises.note) = (nil, false) }
        if let candidate = pick, candidate == choice.winner { (pick, advises.pick) = (nil, false) }
    }

    private var suggested: String { suggestion?.winner ?? "" }
    private var isAnother: Bool { pick != nil && pick != "" && suggested != "" && pick != suggested }

    /// The words of the suggestion on its own card are the suggestion's. Everywhere else the owner's words are the owner's.
    mutating func writes(_ text: String, on view: MediaDeskView) {
        let isAdvice = view == .card && advises.note && !isAnother && !text.isEmpty && text == suggestion?.note
        note = isAdvice ? nil : text
    }

    mutating func picks(_ candidate: String, on view: MediaDeskView) {
        pick = view == .card && advises.pick && candidate != "" && candidate == suggested ? nil : candidate
    }

    func face(_ view: MediaDeskView) -> MediaDeskFace {
        guard view == .card || view == .shared else { return .init(note: note ?? "", pick: pick ?? "") }
        return .init(note: note ?? (isAnother || !advises.note ? "" : suggestion?.note ?? ""), pick: pick ?? (advises.pick ? suggested : ""))
    }

    /// A press signs what the view shows. It adopts the suggestion only on the card, and only when nothing else stands there.
    func choice(_ disposition: String, on view: MediaDeskView) -> MediaDecisionConfirmation {
        let face = face(view), winner = face.pick.isEmpty ? nil : face.pick
        let keeps = (view == .card || (view == .shared && note == nil && pick == nil)) && disposition == suggestion?.disposition && face.note.trimmed == suggestion?.note &&
            (disposition != "accepted" || winner == nil || winner == suggested)
        return .init(disposition: disposition, note: face.note, winner: winner, suggestion: keeps ? suggestion?.id : nil)
    }
}
