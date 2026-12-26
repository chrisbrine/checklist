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
