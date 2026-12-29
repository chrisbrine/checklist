import ChecklistTrustedControls
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct StripSnapshot: Equatable {
    let item: WatchValue
    let fence: WatchValue
    let advice: MediaSuggestion?
    let note: Data
    let pick: String
    let own: Bool
    let seen: Set<MediaOriginal>
    let decision: MediaDecisionState
    let busy: Bool
    let problems: [String]
    let plan: MediaPublication?
    let previous: StripReceipt?
    let publicationID: String?

    /// What the next press names, whole: the tooltip, VoiceOver and Verification info give it.
    var identity: String {
        let target = item["target"]
        return [("Target", target["id"].string), ("Basis", target["review_basis_signature"].string), ("Suggestion", advice?.id)]
            .compactMap { name, id in id.map { name + " " + StripText.plain($0) } }.joined(separator: "\n")
    }
}

enum StripChoice: Equatable {
    case decide(MediaDecisionConfirmation)
    case clear(MediaSuggestion)
    case previous, withdraw, check, retry, acknowledge, preview, publish, send, close
}

@MainActor @Observable final class StripCard {
    let selection: StripSelection
    let client: ChecklistClient
    let scope: InstallationScope
    let state: MediaCardState
    let desk: MediaRoundDesk
    let gate = StripGuard()
    weak var session: StripSession?
    var seen = Set<MediaOriginal>()
    var selectedAdvice: String?
    var feedback: String?
    var preview: MediaPublication?
    var publicationID: String?
    var play = false
    var failed = false
    var inspecting = false
    var verifying = false
    var editing = false
    var waiting = "changes_requested"
    @ObservationIgnored private var permit: StripPermission?
    @ObservationIgnored private var live = true
    @ObservationIgnored private var observing = false

    init(_ selection: StripSelection, client: ChecklistClient, scope: InstallationScope) {
        self.selection = selection
        self.client = client
        self.scope = scope
        desk = .of(client, WatchID(selection.project, selection.round))
        state = desk.state(.init(mediaReceipt: selection.project, round: selection.round, item: selection.item, target: selection.target))
        desk.open(state, isCard: true, strip: true)
        gate.shortcut = { [weak self] in self?.key($0) }
        gate.refused = { [weak self] in self?.feedback = "Wait for the controls to settle, then press again." }
    }

    func close() {
        guard live else { return }
        live = false
        invalidate()
        desk.close(state, isCard: true, strip: true)
    }

    func invalidate() {
        gate.reset()
        permit?.revoke()
        permit = nil
    }

    var review: MediaReview? {
        guard live, let review = state.review, selection.matches(review) else { return nil }
        return review
    }

    var advice: [MediaSuggestion] {
        guard let item = review?.item else { return [] }
        return item["agent_suggestions"].array.compactMap { row in
            guard let id = row["id"].string else { return nil }
            return MediaSuggestion(item, selecting: id)
        }
    }

    var index: Int { advice.firstIndex { $0.id == selectedAdvice } ?? 0 }
    var shown: MediaSuggestion? { advice.isEmpty ? nil : advice[index] }
    var note: String {
        if state.note.isOwn { return state.note.own }
        if state.pick.isOwn, !state.pick.own.isEmpty, let winner = shown?.winner, state.pick.own.opaqueID != winner.opaqueID { return "" }
        return shown?.note ?? ""
    }

    var snapshot: StripSnapshot? {
        guard let review else { return nil }
        return .init(item: review.item, fence: review.fence, advice: shown, note: Data(note.utf8), pick: state.pick.own,
                     own: state.note.isOwn, seen: seen, decision: state.decision, busy: state.isBusy || state.isReading,
                     problems: state.problems, plan: preview, previous: session?.previous, publicationID: publicationID)
    }

    func display(_ snapshot: StripSnapshot?) {
        gate.reset()
        gate.current = { [weak self] in
            guard let self, let snapshot, live, canPress else { return false }
            return unchanged(snapshot)
        }
        if let id = selectedAdvice, !advice.contains(where: { $0.id == id }) {
            feedback = "This suggestion was replaced."
            selectedAdvice = nil
        }
    }

    // Catch an edit followed by an undo between two render passes, also from a second window.
    private func unchanged(_ displayed: StripSnapshot) -> Bool {
        if observing { return snapshot == displayed }
        observing = true
        return withObservationTracking {
            snapshot == displayed
        } onChange: { [weak self] in
            MainActor.assumeIsolated {
                self?.observing = false
                self?.gate.reset()
            }
        }
    }

    func cycle(_ step: Int) {
        guard advice.count > 1 else { return }
        invalidate()
        selectedAdvice = advice[(index + step + advice.count) % advice.count].id
    }

    func type(_ text: String) {
        write(text, displayed: note)
    }

    func write(_ text: String, displayed: String) {
        // SwiftUI writes the displayed value back when the field gains focus.
        guard !text.utf8.elementsEqual(displayed.utf8) else { return }
        invalidate()
        desk.typeOwn(text, in: state, replacingAdvice: true)
    }

    func key(_ key: String) {
        guard session?.shortcuts == true, onScreen || ["n", "\u{f700}", "\u{f701}"].contains(key) else { return }
        switch key {
        case "s": cycle(1)
        case "n": editing = true
        case "\u{f700}": session?.move(-1)
        case "\u{f701}": session?.move(1)
        case "c" where note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty: requireNote("changes_requested")
        default:
            let control = ["k": "keep", "c": "changes_requested", "a": "accepted", "l": "needs_look"][key] ?? key
            let keptPick = review?.keptIndex(keep).map { key == String($0 + 1) } == true
            gate.focus(keptPick || control == keep?.disposition ? "keep" : control)
        }
    }

    func focusWaitingChoice() {
        gate.focus(keep?.disposition == waiting ? "keep" : waiting)
    }

    func requireNote(_ key: String) {
        waiting = key
        feedback = "Write a note, then press \(StripText.verb(key)) again."
        editing = true
    }

    func own(_ disposition: String, winner: String? = nil) -> MediaDecisionConfirmation {
        let other = winner != nil && winner.opaqueID != shown?.winner.opaqueID
        return .init(disposition: disposition, note: other && !state.note.isOwn ? "" : note, winner: winner)
    }

    var keep: MediaDecisionConfirmation? {
        guard let shown, !state.note.isOwn, !state.pick.isOwn else { return nil }
        return .init(disposition: shown.disposition, note: shown.note, winner: shown.winner, suggestion: shown.id)
    }

    func press(_ action: StripChoice, displayed: StripSnapshot) {
        guard !state.isBusy, !state.isReading, state.outdated == nil, snapshot == displayed, let review,
              canPress, permits(action, on: review) else { feedback = "The item changed. Check it and press again."; return }
        feedback = nil
        invalidate()
        let permission = StripPermission(scope)
        permit = permission
        // A second native view may edit the desk during presence, even changing back before a draw.
        withObservationTracking {
            _ = state.review
            _ = state.note
            _ = state.pick
        } onChange: { permission.revoke() }
        ChecklistClient.$checkPresentation.withValue(permission.check) {
            perform(action, on: review)
        }
    }

    private func perform(_ action: StripChoice, on review: MediaReview) {
        switch action {
        case .decide(let choice): reserve(choice, retry: nil, on: review)
        case .retry:
            if case .unknown(let sent) = state.decision, let choice = sent.choice { reserve(choice, retry: sent, on: review) }
        case .previous: session?.withdrawPrevious(from: self)
        case .check: desk.need(state)
        case .acknowledge: acknowledge()
        case .clear(let advice): desk.clear(advice, in: state)
        case .send, .close:
            session?.present(.round(action == .close ? .close : .send, review.roundID, selection.item))
        default: administrative(action, review)
        }
    }

    private func acknowledge() {
        let receipt = state.decision
        state.isClearing = true
        Task {
            defer { state.isClearing = false }
            if live, state.decision == receipt { await desk.settle(state) }
        }
    }

    private func reserve(_ choice: MediaDecisionConfirmation, retry: MediaSentDecision?, on review: MediaReview) {
        guard state.decision.isUnknown == (retry != nil),
              MediaDecisionStep.decision(review, inspected: seen, choice: choice) == nil else { return }
        state.isSending = true
        let inspected = seen
        session?.pendingReceipt = self
        Task {
            await desk.sendReserved(choice, review, inspected, retry: retry, in: state)
            if live { gate.neutral() }
            guard session?.pendingReceipt === self else { return }
            if case .committed(let id, _) = state.decision.result {
                if session?.advance == true, let waiting = Int(selection.header["waiting_count"].string ?? ""), waiting > 1 {
                    await session?.recorded(self, review: review, command: id.opaqueID)
                }
                if session?.pendingReceipt === self { session?.refresh() }
            }
            if session?.pendingReceipt === self { session?.pendingReceipt = nil }
        }
    }

    private func administrative(_ action: StripChoice, _ review: MediaReview) {
        state.isClearing = true
        Task {
            defer { state.isClearing = false }
            do {
                if action == .preview {
                    try await preparePublication(review)
                    return
                }
                if action == .publish, let preview { try await publish(preview, review) }
                else if action == .withdraw { try await withdraw(review, in: state) }
                gate.neutral()
                desk.follow()
                session?.refresh()
            } catch { feedback = ownerIssue(error) }
        }
    }

    private func publish(_ preview: MediaPublication, _ review: MediaReview) async throws {
        let plan = try await publicationID == nil ? preview.staged(using: client, project: selection.project) : preview
        let confirmation = try MediaPublicationConfirmation(item: selection.item, plan: plan)
        let feature = MediaFeature.publication.scope(for: review.entry)
        let action = try plan.action(review: review, client: client, inspected: review.inspection)
        let reply: OwnerResult
        if let publicationID { reply = try await action.retry(publicationID, using: client, scope: scope, feature: feature) }
        else {
            reply = try await action.send(using: client, scope: scope,
                feature: .init(scope: feature, content: JSONEncoder().encode(confirmation)))
        }
        publicationID = reply.id
        guard try await plan.published(from: reply, client: client, entry: review.entry) != nil else {
            throw ClientError.outcomeUnknown(reply.id)
        }
        try await client.retireFeature(feature, commandID: reply.id)
        publicationID = nil
        self.preview = nil
        feedback = "Published. Inspect the published take before deciding."
    }

    func withdraw(_ review: MediaReview, in affected: MediaCardState) async throws {
        let original = affected.decision
        let action = try review.withdrawal(client)
        let reply = try await action.send(using: client, scope: scope)
        if reply.isPending { throw ClientError.outcomeUnknown(reply.id) }
        if original.isReceipt, affected.decision == original { await desk.settle(affected) }
        feedback = "Decision withdrawn."
    }
}

extension MediaReview {
    var recorded: Bool {
        ["human_ui", "owner_verified"].contains(item["decision"]["origin"].string ?? "") &&
            item["decision"]["disposition"].string != "withdrawn"
    }

    func withdrawal(_ client: ChecklistClient) throws -> OwnerAction {
        guard recorded, state == "open" else { throw WatchIssue.changed }
        return try OwnerAction("media_decision_withdraw", project: entry.id.project, subject: entry.id.id, fields: fence.fields) {
            try await recheck(client)
        }
    }
}
