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
                                         framesPerSecond: framesPerSecond, see: see), missing: $missing) {
            panel()
            OwnerInspectionView(targets: pieces.rest, client: client, inspected: $inspected, openingInspects: true)
        }
    }

    private func see(_ id: AnyHashable) {
        if let original = id.base as? MediaOriginal { inspected.insert(original) }
    }

    private func take(_ piece: MediaPieces.Piece) -> TakePiece {
        TakePiece(id: AnyHashable(piece.original), label: piece.label, name: piece.original.name) { [client] in
            let file = try await piece.original.readOriginal(using: client)
            return .init(url: file.url, discard: file.discard)
        }
    }
}

/// One take of the round page. The pictures and every button come from the same loaded review.
struct MediaDecisionCard<Extra: View>: View {
    private static var titles: [String: String] {
        ["accepted": "Accept", "changes_requested": "Changes requested", "needs_look": "Needs look"]
    }

    let review: MediaReview
    let client: ChecklistClient
    let page: TakePage
    @Binding var inspected: Set<MediaOriginal>
    @Binding var note: String
    @Binding var winner: String
    let busy: Bool
    let canDecide: Bool
    let decide: (MediaDecisionConfirmation) -> Void
    let clear: (MediaSuggestion) -> Void
    @ViewBuilder let extra: () -> Extra

    @Environment(\.mediaDecisionDrafts) private var drafts
    @State private var missing: String?
    @State private var seeded: String?

    var body: some View {
        MediaCardPictures(pieces: .init(review.evidence, item: review.item, schema: review.round["type_revision"]["schema"]), client: client,
                          page: page, inspected: $inspected, missing: $missing, framesPerSecond: MediaTakeLabel.rate(review.metadata)) {
            if let text = review.metadata["hint"].display, !text.isEmpty { MediaCardHint(text: text) }
            if canDecide, !review.dispositions.isEmpty { decision }
            extra()
        }
        .task(id: review.suggestion?.id) { await seedNote() }
    }

    @ViewBuilder private var decision: some View {
        if let suggestion = review.suggestion { advice(suggestion) }
        if review.candidates.count > 1 { MediaCandidatePicker(review: review, winner: $winner) }
        TextField("Decision note", text: $note, axis: .vertical).textFieldStyle(.roundedBorder).lineLimit(1...16)
            .accessibilityLabel("Decision note for \(name)")
        ViewThatFits(in: .horizontal) {
            HStack(spacing: Spacing.small) { buttons }
            VStack(alignment: .leading, spacing: Spacing.small) { buttons }
        }.disabled(busy)
        OwnerStepHint(text: busy ? "Working…" : blocked ?? noteStep)
    }

    private func advice(_ suggestion: MediaSuggestion) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: Spacing.small) {
            Text(suggestion.reason).checklistFont(.captionStrong).fixedSize(horizontal: false, vertical: true)
            if suggestion.isFlag {
                Button("Clear flag") { clear(suggestion) }.buttonStyle(.link).checklistFont(.caption).disabled(busy)
                    .accessibilityLabel("Clear flag, \(name)")
            }
        }
    }

    @ViewBuilder private var buttons: some View {
        let suggestion = review.suggestion, mine = review.item["decision"] == .null ? nil : review.item["disposition"].string
        if let suggestion { button("Keep", suggestion.disposition, prominent: true) }
        ForEach(MediaSuggestion.choices.filter(review.dispositions.contains), id: \.self) { choice in
            let suggested = suggestion?.disposition == choice
            button((Self.titles[choice] ?? choice) + (suggested ? " (suggested)" : mine == choice ? " ✓" : ""), choice, prominent: mine == choice)
        }
    }

    @ViewBuilder private func button(_ title: String, _ choice: String, prominent: Bool) -> some View {
        let confirmed = confirmation(choice), step = MediaDecisionStep.decision(review, inspected: inspected, choice: confirmed)
        let button = Button(title) { decide(confirmed) }.disabled(step != nil).help(step ?? title)
            .accessibilityLabel("\(title), \(name)").accessibilityHint(step ?? "")
        if prominent { button.buttonStyle(.borderedProminent).tint(.checklistAccent) } else { button }
    }

    /// An unchanged suggestion is kept as it is. Any other choice or note is the owner's own decision.
    private func confirmation(_ choice: String) -> MediaDecisionConfirmation {
        .init(disposition: choice, note: note, winner: review.candidates.count > 1 && !winner.isEmpty ? winner : nil,
              suggestion: review.suggestion.flatMap { $0.keeps(choice, note: note) ? $0.id : nil })
    }

    private var name: String { MediaTakeLabel.text(review.metadata) ?? review.target.text("title") ?? review.targetID }

    /// The same rule as the buttons. While a picture is missing, the pictures say what they wait for.
    private var blocked: String? {
        guard let step = MediaDecisionStep.any(review, inspected: inspected) else { return nil }
        return step == MediaDecisionStep.inspection(review, inspected: inspected) ? missing ?? step : step
    }

    private var noteStep: String? {
        note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "Write a note to request changes." : nil
    }

    /// The suggestion's note goes once into an empty note box. A note that the owner saved before comes first.
    private func seedNote() async {
        guard let suggestion = review.suggestion, seeded != suggestion.id, !suggestion.note.isEmpty else { return }
        let saved = try? await drafts?.read(client, .init(review.entry.id.project ?? "", review.roundID))[review.entry.id.id.opaqueID]
        guard !Task.isCancelled else { return }
        seeded = suggestion.id
        if note.isEmpty, saved?["note"].string?.isEmpty != false { note = suggestion.note }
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
