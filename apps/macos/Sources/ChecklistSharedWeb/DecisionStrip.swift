import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct DecisionStrip: View {
    let session: StripSession
    private func problem(_ card: StripCard) -> some View {
        HStack {
            Text(card.state.problems.first ?? (card.state.isReading ? "Checking the selected item…" : "The selected take changed. Refresh to inspect it."))
            Button("Refresh") { card.desk.follow(); session.refresh() }
        }.padding(10)
    }

    var body: some View {
        if let card = session.card {
            if let review = card.review, let snapshot = card.snapshot {
                StripContents(card: card, review: review, displayed: snapshot)
                    .id(ObjectIdentifier(card))
            } else {
                problem(card)
            }
        } else { closed }
    }

    private func followUp(_ round: String) -> () -> Void { { session.present(.round(.successor, round, nil)) } }

    @ViewBuilder private var closed: some View {
        if let notice = session.notice {
            HStack {
                Text(notice).foregroundStyle(.secondary)
                if let round = session.closedRound {
                    Button("Create follow-up round…", action: followUp(round))
                }
            }.padding(10)
        }
    }
}

struct StripContents: View {
    @Bindable var card: StripCard
    let review: MediaReview
    let displayed: StripSnapshot
    @FocusState private var writing: Bool
    @State private var previewID = UUID()
    @State private var fullNote = false
    @State private var noteWidth: CGFloat = 210
    @Environment(\.accessibilityReduceMotion) private var reduced
    private var title: String { StripText.plain(MediaTakeLabel.text(review.metadata) ?? review.target["title"].string ?? review.targetID) }
    private var schema: WatchValue { review.round["type_revision"]["schema"] }
    private var loop: Bool { schema["layout"]["loop"].bool == true }
    private var pictures: [MediaOriginal] { review.stripPictures }
    private var inspected: Bool { review.inspection != nil && Set(review.evidence).isSubset(of: displayed.seen) }
    private var eligible: Bool { !displayed.busy && card.state.outdated == nil && !review.hasContextAttention }
    private var ready: Bool { inspected && eligible }
    private var needsPlay: Bool { (!loop || reduced) && pictures.contains { TakeKind(name: $0.name) == .movie } }
    private var overflow: Bool { StripText.overflow(card.note, width: noteWidth) }

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            Divider()
            if let previous = displayed.previous, previous.review.entry.id != review.entry.id {
                HStack {
                    receiptNote(previous.label)
                    button("previous", "Withdraw", .previous, enabled: eligible && !previous.state.isBusy)
                }
                .padding(6).background(.green.opacity(0.12), in: RoundedRectangle(cornerRadius: 9))
                .onHover { card.session?.hovering = $0 }
            }
            HStack(spacing: 12) {
                previews
                VStack(alignment: .leading, spacing: 3) {
                    HostButton(gate: card.gate, key: "title", title: title)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Text(status).foregroundStyle(.secondary).font(.callout)
                    details
                }
                more
            }
            if let problem = card.state.problems.first ?? card.feedback {
                Text(verbatim: problem).foregroundStyle(.orange).font(.callout).accessibilityAddTraits(.isStaticText)
            }
            if card.state.decision.isUnknown { uncertain }
            else if review.recorded { receipt }
            else { advice; note; choices }
        }
        .padding(.horizontal, 16).padding(.bottom, 12)
        .background(.background)
        .background(StripSurface(gate: card.gate))
        .onChange(of: displayed, initial: true, update)
        .onChange(of: card.state.changes) { if !card.state.isSending { card.session?.refresh() } }
        .onChange(of: card.editing) { writing = card.editing }
        .onChange(of: writing) { card.editing = writing; card.gate.reset() }
        .onChange(of: fullNote) { card.gate.reset() }
        .onChange(of: card.feedback) { card.gate.reset() }
        .task { await Task.yield(); card.gate.neutral() }
        .sheet(isPresented: $card.inspecting) { closerLook }
    }
}

extension StripContents {
    private func update(_ prior: StripSnapshot, _ value: StripSnapshot) {
        if prior.fence != value.fence || prior.item["candidates"] != value.item["candidates"] {
            card.invalidate()
            previewID = UUID()
            card.failed = false
            card.seen = []
            card.play = false
            card.preview = nil
        }
        card.display(value)
        if prior.decision != value.decision || prior.previous != value.previous { card.gate.neutral() }
    }

    private var status: String {
        if card.state.isSending { return "Sending…" }
        if review.hasContextAttention { return "The round’s context changed. An agent must update it first." }
        if card.failed { return "Preview unavailable. Inspect the verified original in Closer look." }
        if inspected { return loop && pictures.contains(where: { TakeKind(name: $0.name) == .movie }) ? "Watched one full loop" : "Originals inspected" }
        if needsPlay && !card.play { return "Play the verified preview first." }
        if pictures.count != review.evidence.count || pictures.count > 3 { return "Inspect each original in Closer look." }
        return "Watching verified originals…"
    }

    private var details: some View {
        Text("Target \(StripText.plain(review.targetID))  ·  Basis \(review.basis.prefix(10))…\(review.basis.suffix(6))")
            .font(.caption.monospaced()).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
            .accessibilityLabel("Target \(review.targetID), basis \(review.basis)")
            .help("Target \(review.targetID)\nBasis \(review.basis)")
    }

    @ViewBuilder private var previews: some View {
        ForEach(Array(pictures.prefix(3)), id: \.self) { file in
            VerifiedThumbnail(file: file, client: card.client, rate: MediaTakeLabel.rate(review.metadata, schema),
                              play: !needsPlay || card.play) { ok in
                if ok { card.seen.insert(file) } else { card.failed = true }
            }
            .id(card.play).id(previewID).frame(width: 64, height: 64).background(.quaternary, in: RoundedRectangle(cornerRadius: 7))
        }
        if needsPlay && !card.play {
            HostButton(gate: card.gate, key: "play", title: "Play") { card.play = true }.fixedSize()
        }
    }

    private var more: some View {
        Menu("More decisions", systemImage: "ellipsis.circle") {
            Button("Closer look…") { card.inspecting = true }
            if let session = card.session {
                @Bindable var settings = session
                Toggle("Go on to the next item", isOn: $settings.advance)
                Toggle("Single-key shortcuts", isOn: $settings.shortcuts)
                Button("Link item ticket…") { session.present(.round(.linkItem, review.roundID, card.selection.item)) }
            }
        }.labelStyle(.iconOnly).menuStyle(.borderlessButton).fixedSize()
    }

    private var closerLook: some View {
        VStack {
            Text(verbatim: title).font(.headline)
            TextField("Decision note", text: .init(get: { card.state.note.own }, set: card.type), axis: .vertical)
                .lineLimit(1...4).accessibilityLabel("Decision note for \(title)")
            ScrollView {
                OwnerInspectionView(targets: review.evidence, client: card.client, inspected: $card.seen, openingInspects: true)
            }
            Button("Done") { card.inspecting = false }.keyboardShortcut(.cancelAction)
        }.padding().frame(width: 680, height: 500)
    }

    @ViewBuilder private var suggestions: some View {
        if card.advice.count > 1 {
            Button { card.cycle(-1) } label: { Image(systemName: "chevron.left") }.accessibilityLabel("Previous suggestion")
            Text("Suggestion \(card.index + 1) of \(card.advice.count)").fontWeight(.medium)
            Button { card.cycle(1) } label: { Image(systemName: "chevron.right") }.accessibilityLabel("Next suggestion")
        }
    }

    @ViewBuilder private var advice: some View {
        if let shown = displayed.advice {
            WatchFlowLayout {
                suggestions
                Label(StripText.plain(shown.reason), systemImage: "text.bubble")
                    .foregroundStyle(Color(nsColor: .systemPurple)).frame(maxWidth: max(200, noteWidth - 40), alignment: .leading)
                    .help("Suggestion " + StripText.plain(shown.id))
                if shown.isFlag {
                    let count = card.advice.filter(\.isFlag).count
                    button("clear", count > 1 ? "Clear \(count) flags" : "Clear flag", .clear(shown), enabled: eligible)
                }
            }.font(.callout)
        }
    }

    private var note: some View {
        VStack(alignment: .leading, spacing: 4) {
            TextField("Decision note", text: .init(get: { card.note }, set: card.type), axis: .vertical)
                .textFieldStyle(.roundedBorder).lineLimit(1...(fullNote ? 9 : 4)).focused($writing)
                .accessibilityLabel("Decision note for \(title)")
                .foregroundStyle(displayed.own ? Color.primary : .secondary)
                .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { noteWidth = $0 }
            if overflow {
                Button("More note text") { fullNote.toggle(); writing = true }
                    .buttonStyle(.link).accessibilityHint("Expand and scroll through the entire decision note.")
            }
            if writing {
                Button("Focus waiting choice") { writing = false; card.gate.focus(card.waiting) }
                    .keyboardShortcut(.return, modifiers: .command).buttonStyle(.link)
            }
        }
    }

    @ViewBuilder private var choices: some View {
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

    private var openChoices: some View {
        WatchFlowLayout(horizontalSpacing: 6, verticalSpacing: 5) {
            if let keep = card.keep {
                let name = review.choices.first { $0.id.opaqueID == keep.winner.opaqueID }?.name
                let verb = keep.disposition == "accepted" && review.candidates.count > 1 ? name.map(StripText.plain) ?? "Accept" : StripText.verb(keep.disposition)
                decision("keep", "Keep · " + verb, keep)
            }
            if review.candidates.count > 1 && review.dispositions.contains("accepted") {
                ForEach(Array(review.choices.enumerated()), id: \.offset) { i, choice in
                    decision(String(i + 1), "Pick \(i + 1) · " + StripText.plain(choice.name), card.own("accepted", winner: choice.id))
                }
            }
            ForEach(review.dispositions, id: \.self) { verb in
                if verb != "accepted" || review.candidates.count <= 1 {
                    decision(verb, StripText.verb(verb), card.own(verb))
                }
            }
        }
    }

    private func decision(_ key: String, _ label: String, _ choice: MediaDecisionConfirmation) -> some View {
        let missing = ["changes_requested", "excluded"].contains(key) && choice.note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let canSend = MediaDecisionStep.decision(review, inspected: card.seen, choice: choice) == nil
        return HostButton(gate: card.gate, key: key, title: label, primary: key == "keep", enabled: ready && (missing || canSend)) {
            if missing { card.requireNote(key) } else { card.press(.decide(choice), displayed: displayed) }
        }.fixedSize()
    }

    private func button(_ key: String, _ label: String, _ action: StripChoice, enabled: Bool, primary: Bool = false) -> some View {
        HostButton(gate: card.gate, key: key, title: label, primary: primary, enabled: enabled) {
            card.press(action, displayed: displayed)
        }.fixedSize()
    }

    private var uncertain: some View {
        VStack(alignment: .leading) {
            Text("It is not certain that this decision arrived.")
            if case .unknown(let sent) = displayed.decision, let choice = sent.choice {
                let name = review.choices.first { $0.id.opaqueID == choice.winner.opaqueID }?.name
                Text(verbatim: [StripText.verb(choice.disposition), name.map(StripText.plain)].compactMap { $0 }.joined(separator: " · "))
                if !choice.note.isEmpty { receiptNote(choice.note) }
            }
            HStack {
                button("check", "Check receipt", .check, enabled: eligible)
                button("retry", "Retry original", .retry, enabled: ready)
            }
        }
    }

    @ViewBuilder private func finish(_ unsent: Int, _ unlinked: Int) -> some View {
        Text("All decided").font(.headline)
        if unsent > 0 { Text("\(unsent) unsent. A closed round cannot send its result.") }
        if unlinked > 0 { Text("\(unlinked) without a linked ticket will reach nobody.") }
        WatchFlowLayout {
            if unsent > 0 { button("send", "Send result to ticket…", .send, enabled: eligible, primary: true) }
            button("close", "Close round…", .close, enabled: eligible)
        }
    }

    @ViewBuilder private func receiptNote(_ text: String) -> some View {
        if StripText.overflow(text, width: noteWidth) {
            Text("More note text").font(.callout)
            ScrollView { Text(verbatim: text).textSelection(.enabled) }.frame(height: 66)
        } else { Text(verbatim: text).textSelection(.enabled) }
    }

    private func outcome(_ decision: WatchValue) -> String {
        let winner = review.choices.first { $0.id.opaqueID == decision["winner_id"].string.opaqueID }
        let name = review.candidates.count > 1 ? winner.map { " · " + StripText.plain($0.name) } : nil
        return StripText.verb(decision["disposition"].string ?? "") + (name ?? "")
    }

    private var receipt: some View {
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
            if let text = decision["note"].string { receiptNote(text) }
            if card.selection.header["waiting_count"].string == "0" {
                finish(unsent, unlinked)
            }
        }
    }
}
