import AppKit
import ChecklistTransport
import WebKit

/// Which take the page shows, and whether it is really on the screen (CL-1023). The strip decides the selected take, so it
/// works only while exactly this take can be seen. That does not depend on the page choosing the right one.
struct StripSight: Equatable {
    /// A page that moves can still show the take, or it has left the screen; `loading` locks while Details fetches its version.
    enum State: String { case shown, moving, leaving, away, loading }
    private(set) var state = State.leaving
    private var take: [OpaqueID?] = []

    init() {}

    init(_ fields: [String: String]) {
        let isAsking = fields["next"]?.isEmpty == false
        state = isAsking ? .leaving : fields["state"].flatMap(State.init) ?? .away
        take = ["round", "item", "target"].map { fields[$0].opaqueID }
    }

    /// What the page says of this take, or nothing when it speaks of another one.
    func state(of selection: StripSelection) -> State? {
        take == [selection.round.opaqueID, selection.item.opaqueID, selection.target.opaqueID] ? state : nil
    }

    func isMoving(_ selection: StripSelection) -> Bool { [.moving, .leaving].contains(state(of: selection)) }
}

extension StripSession {
    /// The answer to a page that asks whether a scroll may go on to the next take.
    private enum Follow: String { case yes, no, later }

    /// A press needs a word of the page that is newer than anything the owner did there.
    func sees(_ selection: StripSelection) -> Bool { !isStale && sight.state(of: selection) == .shown }

    /// The page says what is on its screen. While it asks for another take, nothing can be decided. A take that stays keeps its
    /// place in the strip, and the page then says that it is away.
    func see(_ fields: [String: String]) -> [String: String] {
        let answer = follow
        look(StripSight(fields), answering: fields["heard"])
        // A question from before the page was there is lost with the empty document. So an old word brings it again.
        if isStale, asking == nil { askSoon() }
        return fields["next"]?.isEmpty == false ? ["follow": answer.rawValue] : [:]
    }

    /// A note, an open original and a decision under way belong to their take. A held button may be a press on it.
    private var follow: Follow {
        guard let card else { return .yes }
        if card.state.isBusy || NSEvent.pressedMouseButtons != 0 { return .later }
        return card.editing || card.inspecting ? .no : .yes
    }

    /// The owner scrolled, pressed or typed in the page. Its own thread can be busy and tell that later, so the app asks.
    func stirred() {
        inputs += 1
        card?.gate.reset()
        askSoon()
    }

    private func askSoon() {
        asking?.cancel()
        asking = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(200))
            guard let self, !Task.isCancelled else { return }
            asking = nil
            ask("look")
        }
    }

    /// Brings the selected take back onto the screen.
    func show() { ask("show") }

    /// The owner left the note or an original without words of their own. Then the strip may go on to the take on the screen.
    func released(_ card: StripCard) {
        if !card.editing, !card.inspecting, !card.state.note.isOwn { ask("again") }
    }

    private func ask(_ what: String) {
        page?.evaluateJavaScript("window.dispatchEvent(new CustomEvent('checklistSight', {detail: {ask: '\(what)', number: \(inputs)}}))")
    }

    /// Waits for the end of a scroll that began on this take.
    func rest(on selection: StripSelection, until end: ContinuousClock.Instant) async {
        while isStale || sight.isMoving(selection), ContinuousClock.now < end {
            try? await Task.sleep(for: .milliseconds(10))
        }
    }

    /// The strip and the screen both show this take.
    func isStill(on selection: StripSelection) -> Bool {
        sees(selection) && selected?.item.opaqueID == selection.item.opaqueID && selected?.target.opaqueID == selection.target.opaqueID
    }
}

extension StripCard {
    /// The take of this strip is on the screen of the page.
    var onScreen: Bool { session?.sight.state(of: selection) == .shown }
    var isAway: Bool { session?.sight.state(of: selection) == .away }
    var isLoading: Bool { session?.sight.state(of: selection) == .loading }
    var isMoving: Bool { session?.sight.isMoving(selection) == true }
    var needsShow: Bool { isAway || isLoading }
    var sightStatus: String? {
        if isLoading { return "Loading details…" }
        if isAway { return "Not on the screen." }
        if isMoving { return "Scrolling…" }
        return nil
    }

    /// By the last word of the page the take can be seen, at rest or while the page moves. The loop goes on meanwhile.
    var isInView: Bool { [.shown, .moving].contains(session?.sight.state(of: selection)) }

    /// Only an owner who sees the take on the page can decide it.
    var canPress: Bool { session?.sees(selection) == true }
}
