import Foundation

/// A value on the card that a suggestion may fill in. What the suggestion filled in belongs to it and leaves with it.
/// What the owner typed or picked belongs to the owner: it stays, and only it is saved.
package struct MediaAdvised: Equatable {
    package private(set) var own = ""
    package private(set) var isOwn = false
    package init() {}
    private var advice = ""
    private var suggestion: String?

    package var value: String { isOwn ? own : advice }

    /// What the owner entered in a view. Only in a view that shows the advice, the suggestion's own words are the suggestion's again.
    package mutating func write(_ text: String, isAdvised: Bool) {
        isOwn = !isAdvised || advice.isEmpty || text != advice
        own = isOwn ? text : ""
    }

    /// What this Mac kept for the owner is the owner's, also when an agent says the same.
    package mutating func restore(_ text: String) { (own, isOwn) = (text, true) }

    /// Fills in the advice of a new suggestion, once, where the owner has nothing.
    package mutating func follow(_ suggestion: String?, _ advice: String?) {
        guard suggestion != self.suggestion else { return }
        (self.suggestion, self.advice) = (suggestion, advice ?? "")
        if own.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { (own, isOwn) = ("", false) }
    }
}
