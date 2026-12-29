import ChecklistTrustedControls
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct DecisionStrip: View {
    let session: StripSession
    @State private var height: CGFloat = 0
    private func problem(_ card: StripCard) -> some View {
        HStack {
            Text(card.state.problems.first ?? (card.state.isReading ? StripSession.checking : "The selected take changed. Refresh to inspect it."))
            Button("Refresh") { card.desk.follow(); session.refresh() }
        }.padding(10)
    }

    var body: some View {
        strip.frame(minHeight: session.isChecking ? height : nil, alignment: .topLeading)
    }

    @ViewBuilder private var strip: some View {
        if let card = session.card {
            if let review = card.review, let snapshot = card.snapshot {
                StripContents(card: card, review: review, displayed: snapshot)
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height = $0 }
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
    @State private var fieldWidth: CGFloat = 0
    @State var showExclude = false
    @Environment(\.colorScheme) private var scheme
    var ink: StripInk { StripInk(dark: scheme == .dark) }
    @Environment(\.accessibilityReduceMotion) private var reduced
    var title: String { review.displayTitle }
    private var schema: WatchValue { review.round["type_revision"]["schema"] }
    var loop: Bool { schema["layout"]["loop"].bool == true }
    var pictures: [MediaOriginal] { review.stripPictures }
    private var inspected: Bool { review.inspection != nil && Set(review.evidence).isSubset(of: displayed.seen) }
    var eligible: Bool { !displayed.busy && card.state.outdated == nil && !review.hasContextAttention && card.onScreen }
    var ready: Bool { inspected && eligible }
    private var needsPlay: Bool { (!loop || reduced) && pictures.contains { TakeKind(name: $0.name) == .movie } }
    var compact: Bool { shortWindow && noteWidth < 660 }
    var compactExpanded: Bool { compact && fullNote }
    var inlineAdvice: Bool { displayed.advice.map { !$0.isFlag && card.advice.count == 1 && noteWidth >= 520 } ?? false }
    var horizontalActions: Bool {
        !fullNote && !showExclude && review.state != "draft" && noteWidth >= 560 && review.candidates.count <= 1
    }
    private var noteLines: Int { fullNote ? (compact ? 2 : 9) : (compact ? 2 : (horizontalActions ? 2 : 4)) }
    private var noteFieldWidth: CGFloat { fieldWidth > 0 ? fieldWidth : (horizontalActions ? max(120, noteWidth - 410) : noteWidth) }
    private var overflow: Bool { StripText.overflow(card.note, width: noteFieldWidth, lines: noteLines) }
    private var showNoteOverflow: Bool { !card.state.decision.isUnknown && !review.recorded && overflow }
    private var inlineMoreNote: Bool { (horizontalActions || compact) && showNoteOverflow }
    private var inlineBack: Bool { compact && writing && !card.state.decision.isUnknown && !review.recorded }

    var body: some View {
        stripRows
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: {
                noteWidth = $0
                if let window = card.gate.surface?.window { fit(window) }
            }
            .foregroundStyle(Color(nsColor: ink.title))
            .background(.background)
            .background(StripSurface(gate: card.gate))
            .onChange(of: displayed, initial: true, update)
            .onChange(of: card.state.changes, syncSession)
            .onChange(of: card.editing) { writing = card.editing }
            .onChange(of: writing) { card.editing = writing; card.gate.reset(); card.session?.released(card) }
            .onChange(of: card.inspecting) { card.session?.released(card) }
            .onChange(of: [fullNote, card.verifying, overflow]) { card.gate.reset() }
            .onChange(of: fieldWidth) { if let window = card.gate.surface?.window { fit(window) } }
            .onChange(of: card.feedback) { card.gate.reset() }
            .onReceive(NotificationCenter.default.publisher(for: NSWindow.didResizeNotification), perform: windowResized)
            .task { await Task.yield(); if let window = card.gate.surface?.window { fit(window) }; card.gate.neutral() }
            .sheet(isPresented: $card.inspecting) { closerLook }
    }
}

extension StripContents {
    private var stripRows: some View {
        VStack(alignment: .leading, spacing: 0) {
            Divider()
            VStack(alignment: .leading, spacing: compactExpanded ? 2 : (compact ? 4 : 6)) {
                previousReceipt
                HStack(spacing: compact ? 10 : 12) { previews; heading; more }
                if card.verifying { verification }
                if let problem {
                    Text(verbatim: problem).foregroundStyle(Color(nsColor: ink.warning)).font(.callout).accessibilityAddTraits(.isStaticText)
                }
                stripBody
            }
            .padding(.horizontal, compact ? 12 : 16)
            .padding(.top, compactExpanded ? 2 : (compact ? 4 : 8))
            .padding(.bottom, compactExpanded ? 3 : (compact ? 6 : 10))
        }
    }

    @ViewBuilder private var stripBody: some View {
        if card.state.decision.isUnknown { uncertain }
        else if review.recorded { receipt }
        else {
            if !inlineAdvice { advice }
            decisionRow
        }
    }

    private func syncSession() {
        // The sending strip refreshes once, after it has bound its receipt.
        if !card.state.isSending, card.session?.pendingReceipt !== card { card.session?.refresh() }
    }

    private func windowResized(_ change: Notification) {
        if let window = change.object as? NSWindow, window === card.gate.surface?.window { fit(window) }
    }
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
        VStack(alignment: .leading, spacing: compactExpanded ? 0 : (compact ? 1 : 2)) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                HostButton(gate: card.gate, key: "title", title: title, help: displayed.identity)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(height: compactExpanded ? 18 : nil)
                if inlineAdvice, let shown = displayed.advice {
                    adviceLabel(shown).lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            statusRow
        }.frame(minHeight: compactExpanded ? 33 : (compact ? 38 : 42))
    }

    private var statusRow: some View {
        HStack(spacing: 8) {
            if let status {
                Text(status).foregroundStyle(Color(nsColor: card.failed && card.onScreen ? ink.warning : ink.detail)).font(.callout)
            }
            if card.isAway {
                Button("Show") { card.session?.show() }
                    .buttonStyle(.link)
                    .foregroundStyle(Color(nsColor: ink.link))
                    .font(.callout.weight(.medium))
                    .accessibilityLabel("Show \(title)")
                    .accessibilityHint("Brings this take back onto the screen.")
            } else if card.failed {
                Button("Retry", action: retryPreview)
                    .buttonStyle(.link)
                    .foregroundStyle(Color(nsColor: ink.link))
                    .font(.callout.weight(.medium))
                    .accessibilityHint("Retry loading the verified preview.")
            }
            if inlineMoreNote { moreNoteButton }
            if inlineBack { backButton }
        }.frame(minHeight: compactExpanded ? 15 : 18, alignment: .leading)
    }

    private func retryPreview() {
        card.invalidate()
        card.failed = false
        card.seen = []
        previewID = UUID()
    }

    private var decided: Bool { review.recorded && !card.state.decision.isUnknown }

    /// Why the owner cannot decide yet. A take that is ready or decided says nothing.
    private var status: String? {
        if card.state.isSending { return "Sending…" }
        if review.hasContextAttention { return "The round’s context changed. An agent must update it first." }
        if card.isAway { return "Not on the screen." }
        if card.isMoving { return "Scrolling…" }
        if card.failed { return "Preview unavailable. Inspect in Closer look." }
        if inspected || decided { return nil }
        if needsPlay && !card.play { return "Press Play to watch the verified preview." }
        if pictures.count != review.evidence.count { return "Inspect each original in Closer look." }
        return waitingCopy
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
                          play: !needsPlay || card.play, onScreen: { [weak card] in card?.isInView == true },
                          isSettled: { [weak card] in card?.canPress == true }) { ok in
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

    private var moreNoteButton: some View {
        Button("More note text") { fullNote = true; writing = true }
            .buttonStyle(.link).foregroundStyle(Color(nsColor: ink.link))
            .font(.callout.weight(.medium))
            .fixedSize(horizontal: true, vertical: false)
            .accessibilityHint(fullNote
                ? "Scroll in the note field to read the rest of the decision note."
                : "Expand and scroll through the entire decision note.")
    }

    private var backButton: some View {
        Button("Back to \(StripText.verb(card.waiting))") {
            writing = false
            fullNote = false
            DispatchQueue.main.async { card.focusWaitingChoice() }
        }
            .keyboardShortcut(.return, modifiers: .command)
            .buttonStyle(.link).foregroundStyle(Color(nsColor: ink.link))
            .font(.callout.weight(.medium))
            .fixedSize(horizontal: true, vertical: false)
    }

    var note: some View {
        VStack(alignment: .leading, spacing: 4) {
            TextField("", text: .init(get: { card.note }, set: card.type),
                      prompt: Text("Decision note").foregroundColor(Color(nsColor: ink.detail)), axis: .vertical)
                .textFieldStyle(.roundedBorder).lineLimit(1...noteLines).focused($writing)
                .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { fieldWidth = $0 }
                .accessibilityLabel("Decision note for \(title)")
                .foregroundStyle(Color(nsColor: displayed.own ? ink.title : ink.detail))
            if overflow && !inlineMoreNote { moreNoteButton }
            if writing && !inlineBack { backButton }
        }
    }
}
