import ChecklistTrustedControls
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

extension StripContents {
    func button(_ key: String, _ label: String, _ action: StripChoice, enabled: Bool, primary: Bool = false) -> some View {
        HostButton(gate: card.gate, key: key, title: label, style: (primary, enabled)) {
            card.press(action, displayed: displayed)
        }.fixedSize()
    }

    var decisionRow: some View {
        let layout = horizontalActions
            ? AnyLayout(HStackLayout(alignment: .top, spacing: 8))
            : AnyLayout(VStackLayout(alignment: .leading, spacing: compact ? 4 : 6))
        return layout {
            note
            if horizontalActions { inlineChoices } else { choices }
        }
    }

    private var inlineChoices: some View {
        HStack(spacing: 6) {
            if let keep = card.keep { decision("keep", review.keepLabel(keep), keep) }
            ForEach(availableVerbs, id: \.self) { verb in decision(verb, StripText.verb(verb), card.own(verb)) }
        }.fixedSize()
    }

    var waitingCopy: String {
        let unseen = pictures.filter { !displayed.seen.contains($0) }
        if unseen.contains(where: { TakeKind(name: $0.name) == .movie }) {
            if !loop { return "Watch the preview to the end." }
            return pictures.count > 1 ? "Watch one full loop of each take." : "Watch one full loop."
        }
        if unseen.contains(where: { $0.name.lowercased().hasSuffix(".gif") }) {
            return pictures.count > 1 ? "Watch one full loop of each picture." : "Watch one full loop."
        }
        return pictures.count > 1 ? "Look at each picture for a second." : "Look at the picture for a second."
    }

    var closerLook: some View {
        VStack {
            Text(verbatim: title).font(.headline)
            TextField("Decision note", text: .init(get: { card.state.note.own }, set: { card.write($0, displayed: card.state.note.own) }), axis: .vertical)
                .lineLimit(1...4).accessibilityLabel("Decision note for \(title)")
            ScrollView { OwnerInspectionView(targets: review.evidence, client: card.client, inspected: $card.seen, openingInspects: true) }
            Button("Done") { card.inspecting = false }.keyboardShortcut(.cancelAction)
        }.padding().frame(width: 680, height: 500)
    }

    @ViewBuilder private var suggestions: some View {
        if card.advice.count > 1 {
            HStack(spacing: 6) {
                Button { card.cycle(-1) } label: { Image(systemName: "chevron.left") }.accessibilityLabel("Previous suggestion")
                Text("\(card.index + 1) of \(card.advice.count)").fontWeight(.medium)
                    .accessibilityLabel("Suggestion \(card.index + 1) of \(card.advice.count)")
                Button { card.cycle(1) } label: { Image(systemName: "chevron.right") }.accessibilityLabel("Next suggestion")
            }
        }
    }

    func adviceLabel(_ shown: MediaSuggestion) -> some View {
        Label(StripText.attribution(shown, in: displayed.item), systemImage: "text.bubble")
            .font(.callout).foregroundStyle(Color(nsColor: ink.suggestion)).help("Suggestion " + StripText.plain(shown.id))
    }

    @ViewBuilder var advice: some View {
        if let shown = displayed.advice {
            WatchFlowLayout {
                suggestions
                adviceLabel(shown).frame(maxWidth: max(200, noteWidth - 40), minHeight: 22, alignment: .leading)
                if shown.isFlag {
                    let count = card.advice.filter(\.isFlag).count
                    button("clear", count > 1 ? "Clear \(count) flags" : "Clear flag", .clear(shown), enabled: eligible)
                }
            }.font(.callout)
        }
    }

    var openChoices: some View {
        WatchFlowLayout(horizontalSpacing: 6, verticalSpacing: 5) {
            if let keep = card.keep { decision("keep", review.keepLabel(keep), keep) }
            if review.candidates.count > 1 && review.dispositions.contains("accepted") { picks }
            ForEach(availableVerbs, id: \.self) { verb in decision(verb, StripText.verb(verb), card.own(verb)) }
        }
    }

    private var picks: some View {
        ForEach(Array(review.choices.enumerated()), id: \.offset) { i, choice in
            if i != review.keptIndex(card.keep) {
                decision(String(i + 1), StripText.pick(i + 1, name: choice.name), card.own("accepted", winner: choice.id))
            }
        }
    }

    var availableVerbs: [String] {
        review.dispositions.filter { verb in
            if verb == "excluded" && !showExclude { return false }
            if verb == "accepted" && review.candidates.count > 1 { return false }
            return card.keep?.disposition != verb
        }
    }

    func decision(_ key: String, _ label: String, _ choice: MediaDecisionConfirmation) -> some View {
        let missing = ["changes_requested", "excluded"].contains(key) && choice.note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let canSend = MediaDecisionStep.decision(review, inspected: card.seen, choice: choice) == nil
        return HostButton(gate: card.gate, key: key, title: label, style: (key == "keep", ready && (missing || canSend))) {
            if missing { card.requireNote(key) } else { card.press(.decide(choice), displayed: displayed) }
        }.fixedSize()
    }

    @ViewBuilder var choices: some View {
        if review.state == "draft" {
            if let plan = displayed.plan {
                readySet(plan)
                button("publish", card.publicationID != nil ? "Retry original publication" : "Publish these \(plan.items.count) items", .publish, enabled: ready, primary: true)
            } else { button("preview", "Publish and decide…", .preview, enabled: ready, primary: true) }
        } else {
            openChoices
        }
    }

    private func readySet(_ plan: MediaPublication) -> some View {
        ScrollView { ForEach(plan.items.indices, id: \.self) { Text(verbatim: plan.items[$0].title) } }.frame(maxHeight: 100)
    }

    @ViewBuilder var previousReceipt: some View {
        if let previous = displayed.previous, previous.review.entry.id != review.entry.id {
            HStack {
                receiptNote(previous.label)
                button("previous", "Withdraw", .previous, enabled: eligible && !previous.state.isBusy)
            }
            .padding(6).background(.green.opacity(0.12), in: RoundedRectangle(cornerRadius: 9))
            .onHover { card.session?.hovering = $0 }
        }
    }

    var uncertain: some View {
        VStack(alignment: .leading) {
            Text("It is not certain that this decision arrived.")
            if case .unknown(let sent) = displayed.decision, let choice = sent.choice {
                let name = review.name(ofCandidate: choice.winner)
                Text(verbatim: [StripText.verb(choice.disposition), name.map(StripText.quoted)].compactMap { $0 }.joined(separator: " · "))
                if !choice.note.isEmpty { receiptNote(choice.note) }
            }
            HStack {
                button("check", "Check receipt", .check, enabled: eligible)
                button("retry", "Retry original", .retry, enabled: ready)
            }
        }
    }

    @ViewBuilder private func finish(_ unsent: Int, _ unlinked: Int) -> some View {
        Text(verbatim: card.selection.summary(unsent: unsent)).font(.headline)
        if unlinked > 0 { Text("\(unlinked) without a linked ticket will reach nobody.") }
        WatchFlowLayout {
            if unsent > 0 { button("send", "Send result to ticket…", .send, enabled: eligible, primary: true) }
            else {
                HostButton(gate: card.gate, key: "next", title: card.selection.nextTitle, style: (true, eligible)) {
                    card.session?.openNext(card.selection)
                }.fixedSize()
            }
            button("close", "Close round…", .close, enabled: eligible)
        }
    }

    @ViewBuilder func receiptNote(_ text: String) -> some View {
        if StripText.overflow(text, width: noteWidth) {
            Text("More note text").font(.callout)
            ScrollView { Text(verbatim: text).textSelection(.enabled) }.frame(height: 66)
        } else { Text(verbatim: text).textSelection(.enabled) }
    }

    private func outcome(_ decision: WatchValue) -> String {
        let name = review.name(ofCandidate: decision["winner_id"].string).map { " · " + StripText.quoted($0) }
        return StripText.verb(decision["disposition"].string ?? "") + (name ?? "")
    }

    var receipt: some View {
        let decision = review.item["decision"]
        let result = card.selection.result
        let unsent = Int(result["unsent"].string ?? "") ?? 0
        let unlinked = Int(result["without_ticket"].string ?? "") ?? 0
        return VStack(alignment: .leading, spacing: 6) {
            WatchFlowLayout {
                Label("Recorded · " + outcome(decision), systemImage: "checkmark.circle.fill")
                    .padding(.horizontal, 10).padding(.vertical, 5).background(.green.opacity(0.12), in: Capsule())
                button("withdraw", "Withdraw", .withdraw, enabled: eligible)
                if displayed.decision.isReceipt { button("ack", "Done", .acknowledge, enabled: eligible) }
            }
            if let text = decision["note"].string, !text.isEmpty { receiptNote(text) }
            if card.selection.header["waiting_count"].string == "0" {
                finish(unsent, unlinked)
            }
        }
    }
}

extension StripSelection {
    /// One line. The page above has the count of each outcome, and the Close sheet warns about what was not sent.
    func summary(unsent: Int) -> String {
        let total = Int(header["item_count"].string ?? "") ?? 0
        let decided = total > 1 ? "All \(total) decided" : "All decided"
        return unsent > 0 ? decided + " · \(unsent) unsent" : decided
    }

    var nextTitle: String {
        guard let title = nextRound?["title"].string else { return "Create next round…" }
        return "Next round · " + StripText.plain(title)
    }
}

enum StripGrid {
    static func columns(width: CGFloat) -> Int { width < 440 ? 2 : (width < 840 ? 4 : 8) }

    static func rows<T>(_ items: [T], columns: Int) -> [[T]] {
        stride(from: 0, to: items.count, by: columns).map { Array(items.dropFirst($0).prefix(columns)) }
    }
}
