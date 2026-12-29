import ChecklistStyle
import ChecklistTransport
import SwiftUI

package extension EnvironmentValues {
    /// Set on the Media review page, where an item shows its pictures beside its decision.
    @Entry var takePage: TakePage? = nil
}

/// The pictures of an item, drawn from its verified originals.
struct MediaCardPictures<Panel: View>: View {
    let pieces: MediaPieces
    let client: ChecklistClient
    let page: TakePage
    @Binding var inspected: Set<MediaOriginal>
    @Binding var missing: String?
    let framesPerSecond: Double?
    @ViewBuilder let panel: () -> Panel

    var body: some View {
        TakeStage(page: page, set: .init(main: pieces.main.map(take), others: pieces.others.map(take), seen: Set(inspected.map(AnyHashable.init)),
                                         playback: pieces.hasPlayer ? .player : .loop(framesPerSecond: framesPerSecond), see: see), missing: $missing) {
            panel()
            OwnerInspectionView(targets: pieces.rest, client: client, inspected: $inspected, openingInspects: true)
        }
    }

    private func see(_ id: AnyHashable) {
        if let original = id.base as? MediaOriginal { inspected.insert(original) }
    }

    private func take(_ piece: MediaPieces.Piece) -> TakePiece {
        TakePiece(id: piece.file.map(AnyHashable.init) ?? AnyHashable(piece.label), label: piece.label, name: piece.file?.name ?? "", gap: piece.gap) { [client] in
            guard let file = try await piece.file?.readOriginal(using: client) else { throw CancellationError() }
            return .init(url: file.url, discard: file.discard)
        }
    }
}

/// One take of the round page. The pictures and every button come from the same loaded review.
struct MediaDecisionCard<Extra: View>: View {
    private static var titles: [String: String] {
        ["accepted": "Accept", "changes_requested": "Changes requested", "needs_look": "Needs look"]
    }

    let desk: MediaRoundDesk
    let state: MediaCardState
    let review: MediaReview
    let client: ChecklistClient
    let page: TakePage
    @Binding var inspected: Set<MediaOriginal>
    @ViewBuilder let extra: () -> Extra

    @State private var missing: String?

    var body: some View {
        MediaCardPictures(pieces: state.pieces(for: review), client: client,
                          page: page, inspected: $inspected, missing: $missing, framesPerSecond: MediaTakeLabel.rate(review.metadata, review.round["type_revision"]["schema"])) {
            if let text = review.metadata["hint"].display, !text.isEmpty { MediaCardHint(text: text) }
            if review.state == "open", !state.decision.isUnknown, !review.dispositions.isEmpty { decision }
            extra()
        }
    }

    @ViewBuilder private var decision: some View {
        if let suggestion = review.suggestion { advice(suggestion) }
        if review.candidates.count > 1, !picksDirectly {
            MediaCandidatePicker(review: review, winner: Binding { state.pick.value } set: { desk.choose($0, in: state) },
                                 choices: state.choices(for: review))
        }
        TextField("Decision note", text: Binding { state.text } set: { desk.type($0, in: state) }, axis: .vertical).textFieldStyle(.roundedBorder).lineLimit(1...16)
            .accessibilityLabel("Decision note for \(name)")
        ViewThatFits(in: .horizontal) {
            HStack(spacing: Spacing.small) { buttons }
            VStack(alignment: .leading, spacing: Spacing.small) { buttons }
        }.disabled(state.isBusy)
        OwnerStepHint(text: state.isBusy ? "Working…" : blocked ?? next)
    }

    private func advice(_ suggestion: MediaSuggestion) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: Spacing.small) {
            Text(suggestion.reason).checklistFont(.captionStrong).fixedSize(horizontal: false, vertical: true)
            if suggestion.isFlag {
                Button("Clear flag") { desk.clear(suggestion, in: state) }.buttonStyle(.link).checklistFont(.caption).disabled(state.isBusy)
                    .accessibilityLabel("Clear flag, \(name)")
            }
        }
    }

    @ViewBuilder private var buttons: some View {
        let suggestion = review.suggestion, mine = review.item["decision"] == .null ? nil : review.item["disposition"].string
        if picksDirectly { ForEach(state.choices(for: review), id: \.id.opaqueID) { pickButton($0.id, $0.name) } }
        else if let suggestion, !isStill { button("Keep", suggestion.disposition, prominent: true) }
        ForEach(MediaSuggestion.choices.filter { review.dispositions.contains($0) && !($0 == "accepted" && picksDirectly) }, id: \.self) { choice in
            let suggested = suggestion?.disposition == choice
            button((Self.titles[choice] ?? choice) + (suggested ? " (suggested)" : mine == choice ? " ✓" : ""), choice, prominent: mine == choice)
        }
    }

    @ViewBuilder private func button(_ title: String, _ choice: String, prominent: Bool) -> some View {
        let confirmed = state.choice(choice), step = MediaDecisionStep.decision(review, inspected: inspected, choice: confirmed)
        let button = Button(title) { Task { await desk.decide(confirmed, on: review, inspected, in: state) } }.disabled(step != nil).help(step ?? title)
            .accessibilityLabel("\(title), \(name)").accessibilityHint(step ?? "")
        if prominent { button.buttonStyle(.borderedProminent).tint(.checklistAccent) } else { button }
    }

    private var isStill: Bool { !review.evidence.isEmpty && review.evidence.allSatisfy { TakeKind(name: $0.name) == .image } }
    /// Among several still pictures, one press on a name approves that picture.
    private var picksDirectly: Bool { isStill && review.candidates.count > 1 && review.dispositions.contains("accepted") }

    private func pickButton(_ candidate: String, _ title: String) -> some View {
        let chosen = review.item["decision"]["winner_id"].string
        let step = MediaDecisionStep.decision(review, inspected: inspected, choice: .init(disposition: "accepted", note: state.text, winner: candidate))
        let isAdvised = review.suggestion?.disposition == "accepted" && review.suggestion?.winner.opaqueID == candidate.opaqueID
        let text = "Pick \(title)" + (chosen.opaqueID == candidate.opaqueID ? " ✓" : isAdvised ? " (suggested)" : "")
        return Button(text) {
            desk.choose(candidate, in: state)
            Task { await desk.decide(state.choice("accepted"), on: review, inspected, in: state) }
        }
        .buttonStyle(.borderedProminent).tint(.checklistAccent).disabled(step != nil).help(step ?? "Approve \(title)")
        .accessibilityLabel("\(text), \(name)").accessibilityHint(step ?? "")
    }

    private var name: String { MediaTakeLabel.text(review.metadata) ?? review.target.text("title") ?? review.targetID }

    /// The same rule as the buttons. While a picture is missing, the pictures say what they wait for.
    private var blocked: String? {
        guard let step = MediaDecisionStep.any(review, inspected: inspected) else { return nil }
        return step == MediaDecisionStep.inspection(review, inspected: inspected) ? missing ?? step : step
    }

    /// What a single button still needs.
    private var next: String? {
        if review.candidates.count > 1, !picksDirectly, state.pick.value.isEmpty { return "Choose the approved candidate to accept one." }
        return state.text.isBlank ? "Write a note to request changes." : nil
    }
}

/// What the agent wants the owner to look at. A long text opens in place.
private struct MediaCardHint: View {
    let text: String
    @State private var isOpen = false

    var body: some View {
        HStack(alignment: .lastTextBaseline, spacing: Spacing.small) {
            Text(text).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).textSelection(.enabled)
                .lineLimit(isOpen ? nil : 3).fixedSize(horizontal: false, vertical: true).help(text)
            if text.count > 240 {
                Button(isOpen ? "Less" : "More") { isOpen.toggle() }.buttonStyle(.link).checklistFont(.caption)
            }
        }
    }
}
