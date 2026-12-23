import ChecklistStyle
import ChecklistTransport
import SwiftUI

/// When a card reads its review again: after a change of the page, and after a step that kept it from doing so.
struct MediaCardTurn: Equatable {
    let version: UUID?
    let busy: Bool
}

/// The review as a card of the round page.
extension OwnerMediaView {
    func card(_ review: MediaReview, on page: TakePage) -> some View {
        MediaDecisionCard(review: review, client: client, page: page, inspected: $inspected, note: $note.value, winner: $winner.value, busy: busy,
                          canDecide: review.state == "open" && decision == nil,
                          decide: { choice in Task { await decide(review, choice) } },
                          clear: { flag in Task { await clear(flag, review) } }) { detail(review) }
    }

    /// Reads the review under a name of its own, because the cards of a page send the same read and one would end the other.
    /// A change can end it too. While the card still waits, it runs again.
    private func latest() async throws -> MediaReview {
        while true {
            do { return try await OwnerReadNamespace.$current.withValue(UUID().uuidString) { try await MediaReview.read(client, entry: entry) } }
            catch is CancellationError where !Task.isCancelled { continue }
        }
    }

    private var isBehind: Bool { page != nil && page?.version != followed && !busy && (review != nil || issue != nil) }

    /// Follows a change of the page. The owner goes on typing, and a running step is not touched.
    @MainActor func follow() async {
        guard isBehind else { return }
        guard review != nil, decision == nil else { return await refresh() }
        let version = page?.version
        do {
            let current = try await latest()
            if !busy, !Task.isCancelled { show(current, of: version) }
        } catch {
            // A replaced take gets a new card in a moment. Only a card that stays says that it is old.
            if case WatchIssue.changed = error { try? await Task.sleep(for: .seconds(1)) }
            if !Task.isCancelled { outdated = ownerIssue(error) }
        }
    }

    private func show(_ current: MediaReview, of version: UUID?) {
        setReview(current)
        (followed, outdated) = (version, nil)
        if issue == ownerIssue(WatchIssue.changed) { issue = nil }
    }

    /// Shows the review as it is after a step of this card. When this read fails, the next change of the page repeats it.
    @MainActor func reread() async { if let current = try? await latest() { setReview(current) } }

    @MainActor private func clear(_ flag: MediaSuggestion, _ review: MediaReview) async {
        await run(ended: Self.unsent) {
            try await flag.clear(from: review, using: client)
            didSend()
            await reread()
        }
    }
}
