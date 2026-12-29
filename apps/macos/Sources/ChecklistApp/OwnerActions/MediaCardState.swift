import ChecklistStyle
import ChecklistTransport
import Observation

/// What became of the owner's last decision on an item. While it is being sent, `MediaCardState.isSending` is true.
package enum MediaDecisionState: Equatable {
    case none
    /// The reply is lost or not final. Nothing else can be sent until it arrives.
    case unknown(MediaSentDecision)
    /// Recorded. This Mac still keeps the receipt.
    case receipt(OwnerResult)
    /// Recorded and settled. The view that sent it can still show the result.
    case settled(OwnerResult)

    package var result: OwnerResult? {
        switch self {
        case .none: nil
        case .unknown(let sent): .pending(sent.id)
        case .receipt(let result), .settled(let result): result
        }
    }

    package var isUnknown: Bool { if case .unknown = self { true } else { false } }
    package var isReceipt: Bool { if case .receipt = self { true } else { false } }
}

/// One item of a round, as every view of it shows it. The desk of the round changes it, and the views only draw it.
@MainActor @Observable package final class MediaCardState {
    @ObservationIgnored var entry: InboxEntry
    package private(set) var review: MediaReview?
    package private(set) var note = MediaAdvised()
    package private(set) var pick = MediaAdvised()
    package var decision = MediaDecisionState.none
    package var isSending = false
    package var isClearing = false
    /// Why the last press did nothing.
    package var issue: String?
    /// Why the last read failed. It stays until a read succeeds.
    package var outdated: String?
    /// Why the note is not saved. It stays until it is.
    var unsaved: String?
    /// Counts what this item changed on the server, for the lists around it.
    package var changes = 0
    /// Counts the changes that a form without a review can try again after.
    var chances = 0

    // How many views show the item, and how many of them are cards of the page.
    @ObservationIgnored var viewers = 0
    @ObservationIgnored var cards = 0
    @ObservationIgnored var strips = 0
    var autoSettle: Bool { cards > 0 && strips == 0 }
    /// The lists around views that closed while a decision was being sent. They hear when it ends.
    @ObservationIgnored var left: [() -> Void] = []
    @ObservationIgnored var isBehind = false
    package var isReading = false
    /// How many reads began, and which of them the views show.
    @ObservationIgnored var reads = (begun: 0, shown: 0)
    /// What this Mac kept for the owner before this visit, once it is known.
    @ObservationIgnored private var kept: WatchValue?
    /// The steps of a decision run one after another.
    @ObservationIgnored let steps = TakeTurns(1)
    @ObservationIgnored private var reviewGeneration = 0
    @ObservationIgnored private var cachedArrangement: (generation: Int, version: MediaReviewVersion, pieces: MediaPieces, choices: [(id: String, name: String)])?

    init(_ entry: InboxEntry) { self.entry = entry }

    var id: OpaqueID { entry.id.id.opaqueID }
    package var isBusy: Bool { isSending || isClearing }
    /// Every reason that the owner must read, the newest press first.
    package var problems: [String] { [issue, outdated, unsaved.map { "This note is not saved yet. \($0)" }].compactMap { $0 } }

    // MARK: The note and the pick

    /// The text of the card. The note of a suggestion argues for its own candidate, so it goes while the owner picks another one.
    package var text: String { note.isOwn || !picksAnother ? note.value : "" }

    private var picksAnother: Bool {
        guard pick.isOwn, !pick.own.isEmpty, let suggested = review?.suggestion?.winner else { return false }
        return pick.own.opaqueID != suggested.opaqueID
    }

    /// The owner writes on the card. Returns whether that changed the text.
    func type(_ text: String) -> Bool {
        guard text != self.text else { return false }
        note.write(text, isAdvised: !picksAnother)
        return true
    }

    /// The owner picks on the card, which shows the candidate of the suggestion.
    func choose(_ candidate: String) -> Bool {
        guard candidate.opaqueID != pick.value.opaqueID else { return false }
        pick.write(candidate, isAdvised: true)
        return true
    }

    /// The form of Closer look and Needs You shows no suggestion, so it shows only what the owner entered, and all of that is the owner's.
    func typeOwn(_ text: String, replacingAdvice: Bool = false) -> Bool {
        guard text != note.own || replacingAdvice && !note.isOwn else { return false }
        note.write(text, isAdvised: false)
        return true
    }

    func chooseOwn(_ candidate: String, replacingAdvice: Bool = false) -> Bool {
        guard candidate.opaqueID != pick.own.opaqueID || replacingAdvice && !pick.isOwn else { return false }
        pick.write(candidate, isAdvised: false)
        return true
    }

    /// What this Mac keeps for the owner: only what the owner typed or picked.
    var row: WatchValue? {
        let place = review.map { ($0.targetID, $0.basis) } ?? (kept?["target_id"].string ?? "", kept?["review_basis_signature"].string ?? "")
        let winner = review == nil ? keptPick : pick.own
        guard !note.own.isBlank || !winner.isEmpty else { return nil }
        return .object(["target_id": .string(place.0), "review_basis_signature": .string(place.1), "note": .string(note.own), "winner_id": .string(winner)])
    }

    /// The kept pick waits for the first review, because it counts only for its own target.
    private var keptPick: String { kept?["winner_id"].string ?? "" }

    // MARK: The review

    /// The kept text stands in the box before anything else happens to the item, also before a late receipt that signed it.
    func restore(_ saved: WatchValue?) {
        guard kept == nil else { return }
        kept = saved ?? .null
        if let text = saved?["note"].string, !text.isBlank { note.restore(text) }
    }

    /// Shows the item as the server has it now.
    func show(_ current: MediaReview) {
        let isFirst = review == nil, isSameTarget = review?.targetID.opaqueID == current.targetID.opaqueID && review?.basis == current.basis
        review = current
        reviewGeneration &+= 1
        cachedArrangement = nil
        outdated = nil
        if issue == ownerIssue(WatchIssue.changed) { issue = "The item changed, so your last press did not count." }
        if !isSameTarget { pick = .init() }
        if isFirst, !keptPick.isEmpty, kept?["review_basis_signature"].string == current.basis,
           kept?["target_id"].string.opaqueID == current.targetID.opaqueID { pick.restore(keptPick) }
        note.follow(current.suggestion?.id, current.suggestion?.note)
        pick.follow(current.suggestion?.id, current.suggestion?.winner)
    }

    func pieces(for current: MediaReview) -> MediaPieces { arrangement(for: current).pieces }
    func choices(for current: MediaReview) -> [(id: String, name: String)] { arrangement(for: current).choices }

    private func arrangement(for current: MediaReview) -> (pieces: MediaPieces, choices: [(id: String, name: String)]) {
        if let cached = cachedArrangement, cached.generation == reviewGeneration, cached.version == current.version {
            return (cached.pieces, cached.choices)
        }
        let pieces = MediaPieces(current.evidence, item: current.item, schema: current.round["type_revision"]["schema"])
        let choices: [(id: String, name: String)] = zip(current.candidates, pieces.names).map { (id: $0, name: $1) }.sorted { $0.name < $1.name }
        cachedArrangement = (reviewGeneration, current.version, pieces, choices)
        return (pieces, choices)
    }

    /// Another installation has its own notes and decisions.
    func forget() {
        (review, note, pick, decision, kept) = (nil, .init(), .init(), .none, nil)
        (issue, outdated, unsaved) = (nil, nil, nil)
        reviewGeneration &+= 1; cachedArrangement = nil
    }

    /// A deleted round has no current review to decide.
    func clearDeleted() { (review, outdated) = (nil, nil); reviewGeneration &+= 1; cachedArrangement = nil }

    /// The sent text and pick now stand in the decision. Anything else that the owner typed since stays.
    /// Returns whether something left.
    func sent(_ choice: MediaDecisionConfirmation?) -> Bool {
        guard let choice else { return false }
        let before = row
        if note.isOwn, note.own.trimmed == choice.note.trimmed { note = .init() }
        if pick.isOwn, pick.own.opaqueID == choice.winner.opaqueID { pick = .init() }
        if review == nil, !keptPick.isEmpty, keptPick.opaqueID == choice.winner.opaqueID { kept = .null }
        return row != before
    }

    // MARK: A press

    /// What a press on a button of the card sends: the text and the candidate that the card shows.
    /// An unchanged suggestion is kept as it is. Anything else is the owner's own decision.
    func choice(_ disposition: String) -> MediaDecisionConfirmation {
        let winner = (review?.candidates.count ?? 0) > 1 && !pick.value.isEmpty ? pick.value : nil
        let kept = review?.suggestion.flatMap { $0.keeps(disposition, note: text, winner: winner) ? $0.id : nil }
        return .init(disposition: disposition, note: text, winner: winner, suggestion: kept)
    }
}

/// The originals that this view has shown as a whole. They count only for the review that they belong to.
struct MediaWatched {
    private var version: MediaReviewVersion?
    private var seen = Set<MediaOriginal>()

    init() {}
    init(originals: Set<MediaOriginal>, of review: MediaReview) { (seen, version) = (originals, review.version) }

    func originals(of review: MediaReview) -> Set<MediaOriginal> { version == review.version ? seen : [] }
}

/// What the owner's inspection and choice belong to. Another round, item, target or original needs a new one.
struct MediaReviewVersion: Equatable {
    let fence: WatchValue
    let inspection: MediaInspection?
}

extension MediaReview {
    var version: MediaReviewVersion { .init(fence: fence, inspection: inspection) }
}

extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
    var isBlank: Bool { trimmed.isEmpty }
}
