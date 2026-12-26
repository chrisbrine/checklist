import ChecklistTrustedControls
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
                Text(notice)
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
    @State private var shortWindow = false
    @State var noteWidth: CGFloat = 512
    @State private var showExclude = false
    @Environment(\.colorScheme) private var scheme
    private var ink: StripInk { StripInk(dark: scheme == .dark) }
    @Environment(\.accessibilityReduceMotion) private var reduced
    private var title: String { review.displayTitle }
    private var schema: WatchValue { review.round["type_revision"]["schema"] }
    private var loop: Bool { schema["layout"]["loop"].bool == true }
    private var pictures: [MediaOriginal] { review.stripPictures }
    private var inspected: Bool { review.inspection != nil && Set(review.evidence).isSubset(of: displayed.seen) }
    var eligible: Bool { !displayed.busy && card.state.outdated == nil && !review.hasContextAttention }
    var ready: Bool { inspected && eligible }
    private var needsPlay: Bool { (!loop || reduced) && pictures.contains { TakeKind(name: $0.name) == .movie } }
    private var compact: Bool { shortWindow && noteWidth < 620 && pictures.count > 2 }
    private var noteLines: Int { compact ? (fullNote ? 3 : 2) : (fullNote ? 9 : 4) }
    private var overflow: Bool { StripText.overflow(card.note, width: noteWidth, lines: noteLines) }

    var body: some View {
        VStack(alignment: .leading, spacing: compact ? 4 : 7) {
            Divider()
            previousReceipt
            HStack(spacing: 12) { previews; heading; more }
            if card.verifying { verification }
            if let problem {
                Text(verbatim: problem).foregroundStyle(Color(nsColor: ink.warning)).font(.callout).accessibilityAddTraits(.isStaticText)
            }
            if card.state.decision.isUnknown { uncertain }
            else if review.recorded { receipt }
            else { advice; note; choices }
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { noteWidth = $0 }
        .foregroundStyle(Color(nsColor: ink.title))
        .padding(.horizontal, 16).padding(.bottom, 12)
        .background(.background)
        .background(StripSurface(gate: card.gate))
        .onChange(of: displayed, initial: true, update)
        .onChange(of: card.state.changes) {
            // The sending strip refreshes once, after it has bound its receipt.
            if !card.state.isSending, card.session?.pendingReceipt !== card { card.session?.refresh() }
        }
        .onChange(of: card.editing) { writing = card.editing }
        .onChange(of: writing) { card.editing = writing; card.gate.reset() }
        .onChange(of: [fullNote, card.verifying]) { card.gate.reset() }
        .onChange(of: card.feedback) { card.gate.reset() }
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.didResizeNotification)) { change in
            if let window = change.object as? NSWindow, window === card.gate.surface?.window { fit(window) }
        }
        .task {
            await Task.yield()
            if let window = card.gate.surface?.window { fit(window) }
            card.gate.neutral()
        }
        .sheet(isPresented: $card.inspecting) { closerLook }
    }
}

extension StripContents {
    private func fit(_ window: NSWindow) {
        let short = window.contentLayoutRect.height < 580
        if short != shortWindow { card.gate.reset(); shortWindow = short }
    }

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

    private var problem: String? { StripText.noteIssue(card.note) ?? card.state.problems.first ?? card.feedback }

    /// The room for the status stays, so that nothing moves when the take is ready.
    private var heading: some View {
        VStack(alignment: .leading, spacing: 2) {
            HostButton(gate: card.gate, key: "title", title: title, help: displayed.identity)
                .frame(maxWidth: .infinity, alignment: .leading)
            if let status { Text(status).foregroundStyle(Color(nsColor: ink.detail)).font(.callout) }
        }.frame(minHeight: 42)
    }

    private var decided: Bool { review.recorded && !card.state.decision.isUnknown }

    /// Why the owner cannot decide yet. A take that is ready or decided says nothing.
    private var status: String? {
        if card.state.isSending { return "Sending…" }
        if review.hasContextAttention { return "The round’s context changed. An agent must update it first." }
        if card.failed { return "Preview unavailable. Inspect the verified original in Closer look." }
        if inspected || decided { return nil }
        if needsPlay && !card.play { return "Play the verified preview first." }
        if pictures.count != review.evidence.count { return "Inspect each original in Closer look." }
        return "Watching verified originals…"
    }

    /// The exact target, basis and suggestion of the next press, whole and only on request.
    private var verification: some View {
        VStack(alignment: .leading, spacing: 2) {
            // Each line reads its own words. SwiftUI never ends when it is asked for a label on selectable text, and the app stops.
            ForEach(displayed.identity.split(separator: "\n"), id: \.self) { Text(verbatim: String($0)) }
        }
        .font(.caption.monospaced()).foregroundStyle(Color(nsColor: ink.detail))
        .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
    }

    @ViewBuilder private var previews: some View {
        if !pictures.isEmpty {
            let columns = compact ? 4 : StripGrid.columns(width: noteWidth)
            let size: CGFloat = compact || pictures.count > 3 ? 32 : 36
            VStack(spacing: 5) {
                ForEach(StripGrid.rows(pictures, columns: columns), id: \.self) { row in
                    previewRow(row, size: size)
                }
            }.fixedSize()
        }
        if needsPlay && !card.play {
            HostButton(gate: card.gate, key: "play", title: "Play") { card.play = true }.fixedSize()
        }
    }

    private func previewRow(_ row: [MediaOriginal], size: CGFloat) -> some View {
        HStack(spacing: 5) {
            ForEach(row, id: \.self) { file in
                thumbnail(file).frame(width: size, height: size)
                    .background(.quaternary, in: RoundedRectangle(cornerRadius: 5))
            }
        }
    }

    private func thumbnail(_ file: MediaOriginal) -> some View {
        VerifiedThumbnail(file: file, client: card.client, rate: MediaTakeLabel.rate(review.metadata, schema),
                          play: !needsPlay || card.play) { ok in
            if ok { card.seen.insert(file) } else { card.failed = true }
        }.id(card.play).id(previewID)
    }

    private func revealExclude() {
        showExclude = true
        card.invalidate()
        if card.note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { card.requireNote("excluded") }
    }

    private var more: some View {
        Menu("More decisions", systemImage: "ellipsis.circle") {
            if review.state == "open", !review.recorded, review.dispositions.contains("excluded") {
                Button("Exclude…", action: revealExclude)
            }
            Button("Closer look…") { card.inspecting = true }
            Toggle("Verification info", isOn: $card.verifying)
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
            TextField("Decision note", text: .init(get: { card.state.note.own }, set: {
                card.write($0, displayed: card.state.note.own)
            }), axis: .vertical)
                .lineLimit(1...4).accessibilityLabel("Decision note for \(title)")
            ScrollView {
                OwnerInspectionView(targets: review.evidence, client: card.client, inspected: $card.seen, openingInspects: true)
            }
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

    @ViewBuilder private var advice: some View {
        if let shown = displayed.advice {
            WatchFlowLayout {
                suggestions
                Label(StripText.attribution(shown, in: displayed.item), systemImage: "text.bubble")
                    .foregroundStyle(Color(nsColor: ink.suggestion))
                    .frame(maxWidth: max(200, noteWidth - 40), minHeight: 22, alignment: .leading)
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
            TextField("", text: .init(get: { card.note }, set: card.type),
                      prompt: Text("Decision note").foregroundColor(Color(nsColor: ink.detail)), axis: .vertical)
                .textFieldStyle(.roundedBorder).lineLimit(1...noteLines).focused($writing)
                .accessibilityLabel("Decision note for \(title)")
                .foregroundStyle(Color(nsColor: displayed.own ? ink.title : ink.detail))
            if overflow {
                Button("More note text") { fullNote.toggle(); writing = true }
                    .buttonStyle(.link).foregroundStyle(Color(nsColor: ink.link)).accessibilityHint("Expand and scroll through the entire decision note.")
            }
            if writing {
                Button("Back to \(StripText.verb(card.waiting))") { writing = false; card.focusWaitingChoice() }
                    .keyboardShortcut(.return, modifiers: .command).buttonStyle(.link).foregroundStyle(Color(nsColor: ink.link))
            }
        }
    }

    var openChoices: some View {
        WatchFlowLayout(horizontalSpacing: 6, verticalSpacing: 5) {
            if let keep = card.keep {
                decision("keep", review.keepLabel(keep), keep)
            }
            if review.candidates.count > 1 && review.dispositions.contains("accepted") {
                picks
            }
            ForEach(availableVerbs, id: \.self) { verb in
                decision(verb, StripText.verb(verb), card.own(verb))
            }
        }
    }

    private var picks: some View {
        ForEach(Array(review.choices.enumerated()), id: \.offset) { i, choice in
            if i != review.keptIndex(card.keep) {
                decision(String(i + 1), StripText.pick(i + 1, name: choice.name), card.own("accepted", winner: choice.id))
            }
        }
    }

    private var availableVerbs: [String] {
        review.dispositions.filter { verb in
            if verb == "excluded" && !showExclude { return false }
            if verb == "accepted" && review.candidates.count > 1 { return false }
            return card.keep?.disposition != verb
        }
    }

    private func decision(_ key: String, _ label: String, _ choice: MediaDecisionConfirmation) -> some View {
        let missing = ["changes_requested", "excluded"].contains(key) && choice.note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let canSend = MediaDecisionStep.decision(review, inspected: card.seen, choice: choice) == nil
        return HostButton(gate: card.gate, key: key, title: label, style: (key == "keep", ready && (missing || canSend))) {
            if missing { card.requireNote(key) } else { card.press(.decide(choice), displayed: displayed) }
        }.fixedSize()
    }

}

enum StripGrid {
    static func columns(width: CGFloat) -> Int {
        if width < 440 { return 2 }
        if width < 840 { return 4 }
        return 8
    }

    static func rows<T>(_ items: [T], columns: Int) -> [[T]] {
        stride(from: 0, to: items.count, by: columns).map { Array(items.dropFirst($0).prefix(columns)) }
    }
}
