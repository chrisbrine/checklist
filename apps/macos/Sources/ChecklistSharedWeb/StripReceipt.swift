import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import Foundation

/// A short-lived presentation of an already committed decision on the same desk.
/// The identity is the earlier, freshly read decision, never the next selected take.
struct StripReceipt: Equatable {
    let id: OpaqueID
    let scope: InstallationScope
    let client: ChecklistClient
    let state: MediaCardState
    let review: MediaReview

    static func == (lhs: Self, rhs: Self) -> Bool { lhs.id == rhs.id }

    func matches(_ selection: StripSelection, _ client: ChecklistClient) -> Bool {
        self.client === client && selection.project.opaqueID == review.entry.id.project.opaqueID &&
            selection.round.opaqueID == review.roundID.opaqueID && (selection.item.opaqueID != review.entry.id.id.opaqueID || selection.matches(review)) &&
            selection.header["state"].string == "open"
    }

    var label: String {
        let decision = review.item["decision"]
        let winner = review.name(ofCandidate: decision["winner_id"].string)
        return ["Recorded", review.displayTitle, StripText.verb(decision["disposition"].string ?? ""), winner.map(StripText.quoted), decision["note"].string]
            .compactMap { $0.map(StripText.plain) }.filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

extension StripSession {
    func recorded(_ sender: StripCard, review: MediaReview, command: OpaqueID) async {
        let end = ContinuousClock.now + .seconds(4)
        while sender.state.isReading && ContinuousClock.now < end {
            try? await Task.sleep(for: .milliseconds(10))
        }
        await rest(on: sender.selection, until: end)
        guard let current = await committedReview(sender, review), current.records(review),
              pendingReceipt === sender, let selected, selected.sameRound(as: sender.selection),
              card == nil || card?.scope == sender.scope else { return }
        let receipt = StripReceipt(id: command, scope: sender.scope, client: sender.client, state: sender.state, review: current)
        previous = receipt
        // The owner may have scrolled on since the press. Then the page stays where they are.
        if isStill(on: sender.selection) { move(1) }
        expire(receipt)
    }

    private func expire(_ receipt: StripReceipt) {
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

    // An instant page refresh may detach the sending card before its desk starts the follow-up read.
    private func committedReview(_ sender: StripCard, _ review: MediaReview) async -> MediaReview? {
        guard pendingReceipt === sender else { return nil }
        if let latest = sender.state.review, latest.itemRevision > review.itemRevision { return latest }
        let fields = ["round_id": review.roundID]
        let client = sender.client, project = sender.selection.project
        do {
            guard try await client.currentProjectScope(project) == sender.scope else { return nil }
            async let round = client.ownerQuery("media_round_header", project: project, fields: fields)
            async let item = client.ownerQuery("media_item_get", project: project,
                                               fields: ["round_id": review.roundID, "item_id": sender.selection.item])
            return try await MediaReview.of(review.entry, round: round, item: item, checkListedTarget: true)
        } catch { return nil }
    }

    func withdrawPrevious(from sender: StripCard) {
        guard let receipt = previous, receipt.matches(sender.selection, sender.client), receipt.scope == sender.scope,
              receipt.state.decision.result.map({ $0.id.opaqueID == receipt.id }) != false,
              receipt.state !== sender.state, !receipt.state.isBusy, !receipt.state.decision.isUnknown else { return }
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
    /// The name on the card of the page, by the same rule: the take, then the title of the shown target, then that of the item.
    /// A newer draft can rename the item before its target is published.
    var displayTitle: String {
        let names = [MediaTakeLabel.text(metadata), target["title"].string, item["title"].string].compactMap { $0.map(StripText.plain) }
        return names.first { !$0.allSatisfy(\.isWhitespace) } ?? StripText.plain(targetID)
    }

    /// An only candidate was no choice, so it has no name.
    func name(ofCandidate id: String?) -> String? {
        candidates.count > 1 ? choices.first { $0.id.opaqueID == id.opaqueID }?.name : nil
    }

    func records(_ original: MediaReview) -> Bool {
        recorded && state == "open" && entry.id == original.entry.id &&
            targetID.opaqueID == original.targetID.opaqueID && basis == original.basis &&
            itemRevision == original.itemRevision + 1
    }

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
        case .previous: return session?.previous?.state.isBusy == false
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

extension MediaReview {
    func keptIndex(_ keep: MediaDecisionConfirmation?) -> Int? {
        guard let keep, keep.disposition == "accepted", candidates.count > 1 else { return nil }
        return choices.firstIndex { $0.id.opaqueID == keep.winner.opaqueID }
    }

    func keepLabel(_ choice: MediaDecisionConfirmation) -> String {
        if let index = keptIndex(choice) {
            return "Keep · " + StripText.pick(index + 1, name: choices[index].name)
        }
        return "Keep · " + StripText.verb(choice.disposition)
    }
}
