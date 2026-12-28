import AppKit
import ChecklistTransport
import WebKit

/// Which take the page shows, and whether it is really on the screen (CL-1023). The strip decides the selected take, so it
/// works only while exactly this take can be seen. That does not depend on the page choosing the right one.
struct StripSight: Equatable {
    enum State: String { case shown, moving, away }
    private(set) var state = State.moving
    private var take: [OpaqueID?] = []

    init() {}

    init(_ fields: [String: String]) {
        let isAsking = fields["next"]?.isEmpty == false
        state = isAsking ? .moving : fields["state"].flatMap(State.init) ?? .away
        take = ["round", "item", "target"].map { fields[$0].opaqueID }
    }

    /// What the page says of this take, or nothing when it speaks of another one.
    func state(of selection: StripSelection) -> State? {
        take == [selection.round.opaqueID, selection.item.opaqueID, selection.target.opaqueID] ? state : nil
    }
}

extension StripSession {
    /// The answer to a page that asks whether a scroll may go on to the next take.
    private enum Follow: String { case yes, no, later }

    /// A press needs a word of the page that is newer than anything the owner did there.
    func sees(_ selection: StripSelection) -> Bool { !isStale && sight.state(of: selection) == .shown }

    /// The page says what is on its screen. While it asks for another take, nothing can be decided.
    func see(_ fields: [String: String]) -> [String: String] {
        guard fields["next"]?.isEmpty == false else {
            look(StripSight(fields))
            return [:]
        }
        let answer = follow
        // A take that stays keeps its place in the strip. The page then says that it is away.
        look(StripSight(fields))
        return ["follow": answer.rawValue]
    }

    /// A note, an open original and a decision under way belong to their take. A held button may be a press on it.
    private var follow: Follow {
        guard let card else { return .yes }
        if card.state.isBusy || NSEvent.pressedMouseButtons != 0 { return .later }
        return card.editing || card.inspecting ? .no : .yes
    }

    /// The owner scrolled, pressed or typed in the page. Its own thread can be busy and tell that later, so the app asks.
    func stirred() {
        isStale = true
        card?.gate.reset()
        asking?.cancel()
        asking = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(200))
            if !Task.isCancelled { self?.ask("look") }
        }
    }

    /// Brings the selected take back onto the screen.
    func show() { ask("show") }

    private func ask(_ what: String) {
        page?.evaluateJavaScript("window.dispatchEvent(new CustomEvent('checklistSight', {detail: '\(what)'}))")
    }

    /// Waits for the end of a scroll that began on this take.
    func rest(on selection: StripSelection, until end: ContinuousClock.Instant) async {
        while isStale || sight.state(of: selection) == .moving, ContinuousClock.now < end {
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
    var isMoving: Bool { session?.sight.state(of: selection) == .moving }

    /// Only an owner who sees the take on the page can decide it.
    var canPress: Bool { session?.sees(selection) == true }
}
