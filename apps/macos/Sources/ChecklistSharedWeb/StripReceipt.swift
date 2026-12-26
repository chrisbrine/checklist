import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import Foundation

/// A short-lived presentation of an already committed decision on the same desk.
/// The identity is the earlier, freshly read decision, never the next selected take.
struct StripReceipt: Equatable {
    let id = UUID()
    let scope: InstallationScope
    let client: ChecklistClient
    let state: MediaCardState
    let review: MediaReview

    static func == (lhs: Self, rhs: Self) -> Bool { lhs.id == rhs.id }

    func matches(_ selection: StripSelection, _ client: ChecklistClient) -> Bool {
        self.client === client && selection.project.opaqueID == review.entry.id.project.opaqueID &&
            selection.round.opaqueID == review.roundID.opaqueID && selection.item.opaqueID != review.entry.id.id.opaqueID &&
            selection.header["state"].string == "open"
    }

    var label: String {
        let name = MediaTakeLabel.text(review.metadata) ?? review.target["title"].string ?? review.targetID
        let decision = review.item["decision"]
        let winner = review.choices.first { $0.id.opaqueID == decision["winner_id"].string.opaqueID }?.name
        return ["Recorded", name, StripText.verb(decision["disposition"].string ?? ""), winner, decision["note"].string]
            .compactMap { $0.map(StripText.plain) }.joined(separator: " · ")
    }
}

extension StripSession {
    func recorded(_ sender: StripCard, review: MediaReview) async {
        let end = ContinuousClock.now + .seconds(4)
        while sender.state.isReading && ContinuousClock.now < end {
            try? await Task.sleep(for: .milliseconds(10))
        }
        guard card === sender, let current = sender.state.review, current.recorded,
              current.targetID.opaqueID == review.targetID.opaqueID, current.basis == review.basis,
              current.itemRevision == review.itemRevision + 1 else { return }
        let receipt = StripReceipt(scope: sender.scope, client: sender.client, state: sender.state, review: current)
        previous = receipt
        move(1)
        Task { [weak self] in
            try? await Task.sleep(for: .seconds(8))
            while self?.previous == receipt {
                guard self?.hovering == true || self?.card?.gate.receiptFocused == true else {
                    self?.previous = nil
                    return
                }
                try? await Task.sleep(for: .milliseconds(250))
            }
        }
    }

    func withdrawPrevious(from sender: StripCard) {
        guard let receipt = previous, receipt.matches(sender.selection, sender.client), receipt.scope == sender.scope,
              !receipt.state.isBusy, !receipt.state.decision.isUnknown else { return }
        receipt.state.isClearing = true
        Task {
            defer { receipt.state.isClearing = false }
            do {
                try await sender.withdraw(receipt.review, in: receipt.state)
                if previous == receipt { previous = nil }
                sender.desk.follow()
                refresh()
            } catch { sender.feedback = ownerIssue(error) }
            sender.gate.neutral()
        }
    }
}

extension MediaReview {
    /// Show the native primary slots in the order of the Pick buttons. A reference never replaces a missing primary.
    var stripPictures: [MediaOriginal] {
        let pictures = evidence.filter { TakeKind(name: $0.name) != nil && $0.inlineText == nil }
        let primary = round["type_revision"]["schema"]["layout"]["primary_slot_id"].string
        let rows = item["candidates"].array
        let ordered = choices.compactMap { choice -> MediaOriginal? in
            let row = rows.first { $0["id"].string.opaqueID == choice.id.opaqueID }
            let slot = row?["slots"].array.first { primary == nil || $0["slot_id"].string == primary }
            guard let id = slot?["object_id"].string ?? slot?["reference_id"].string else { return nil }
            return pictures.first { $0.reference == id.opaqueID }
        }
        if primary != nil, ordered.count != candidates.count { return [] }
        return ordered + pictures.filter { !ordered.contains($0) }
    }
}

extension StripCard {
    func permits(_ action: StripChoice, on review: MediaReview) -> Bool {
        guard !review.hasContextAttention else { return false }
        switch action {
        case .decide(let choice): return matches(choice, review)
        case .clear(let selected): return selected == shown && selected.isFlag
        case .withdraw: return review.recorded && !state.decision.isUnknown
        case .check, .retry: return state.decision.isUnknown
        case .acknowledge: return state.decision.isReceipt
        case .previous: return session?.previous != nil
        case .send, .close: return review.recorded
        case .preview, .publish: return publishable(review)
        }
    }

    private func publishable(_ review: MediaReview) -> Bool {
        review.state == "draft" && review.inspection != nil && Set(review.evidence).isSubset(of: seen)
    }

    private func matches(_ choice: MediaDecisionConfirmation, _ review: MediaReview) -> Bool {
        let expected = choice.suggestion == nil ? own(choice.disposition, winner: choice.winner) : keep
        return !review.recorded && expected == choice && expected?.note.utf8.elementsEqual(choice.note.utf8) == true
    }

    func preparePublication(_ review: MediaReview) async throws {
        let target = MediaFeature.publication.scope(for: review.entry)
        let plan = try await MediaPublication.read(client, project: selection.project, round: selection.round)
        try plan.verifySelection(review: review, inspected: review.inspection)
        if let link = try await client.featureCommand(for: target) {
            let result = try await OwnerResult.recoverFeature(link.id, target: target, using: client)
            guard let content = link.content, result.isPending else { throw WatchIssue.changed }
            let saved = try JSONDecoder().decode(MediaPublicationConfirmation.self, from: content)
            let retry = try saved.retryPlan(from: plan)
            guard try MediaPublicationConfirmation(item: selection.item, plan: retry) == saved else { throw WatchIssue.changed }
            preview = retry
            publicationID = link.id
        } else {
            preview = plan
            publicationID = nil
        }
    }
}
