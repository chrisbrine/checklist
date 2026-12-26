@testable import ChecklistOwner
@testable import ChecklistTransport

/// Two native windows, the shared page, Closer look, group decisions and Needs You.
/// Every second run is a sharp one: after each answer it waits until nothing moves, and then compares every view with what the owner did.
/// In the other runs the answers overlap in any way, and only the end is compared.
@MainActor struct MediaDeskRun {
    struct Dice: RandomNumberGenerator {
        var state: UInt64
        mutating func next() -> UInt64 {
            state &+= 0x9E37_79B9_7F4A_7C15
            var value = (state ^ (state >> 30)) &* 0xBF58_476D_1CE4_E5B9
            value = (value ^ (value >> 27)) &* 0x94D0_49BB_1331_11EB
            return value ^ (value >> 31)
        }
    }

    /// What a view shows, also when the state has changed and the view is not drawn again yet.
    private struct Shown {
        let review: MediaReview, choices: [MediaDecisionConfirmation]
    }

    static let dispositions = ["accepted", "changes_requested", "needs_look"]
    let world = MediaDeskWorld(), names = ["a", "b", "c"], isSharp: Bool
    var dice: Dice
    private var count = 0
    private(set) var desk: MediaRoundDesk?
    private weak var last: MediaRoundDesk?
    private(set) var isPageOpen = false, cards = Set<String>(), closerLook: String?, needsYou: String?
    var owners: [String: MediaDeskOwner] = [:], replies = 0
    private var shown: [String: Shown] = [:]
    private(set) var presses: [MediaDeskWorld.Signed] = []
    /// What each item was when the desk was told to follow it, the changes that Needs You heard of, and the items that only Needs You shows.
    private(set) var due: [String: (item: Int, context: Int)] = [:], alone: String?
    var heard = 0, faults: [String] = []
    private(set) var log: [String] = []

    init(seed: UInt64) throws {
        (dice, isSharp) = (Dice(state: seed), seed % 2 == 0)
        for name in names {
            owners[name] = MediaDeskOwner()
            if Bool.random(using: &dice) { world.suggest(name, Int.random(in: 0..<6, using: &dice)) }
        }
        if Int.random(in: 0..<4, using: &dice) == 0 { openNeedsYou("a") } else { enter() }
    }

    // MARK: The windows

    /// The desk lives while one window uses it.
    private mutating func useDesk() -> MediaRoundDesk {
        if let desk = desk ?? last { self.desk = desk; return desk }
        let desk = MediaRoundDesk(world)
        (self.desk, last, shown) = (desk, desk, [:])
        for name in names { owners[name]?.returns() }
        return desk
    }

    mutating func enter() {
        (_, isPageOpen) = (useDesk(), true)
        follow()
        for window in 0..<3 { for name in names { show("\(window)\(name)") } }
    }

    mutating func show(_ card: String) {
        let name = String(card.suffix(1))
        guard isPageOpen, let desk, cards.insert(card).inserted, let state = state(name) else { return }
        if alone == name { alone = nil }
        desk.open(state, isCard: true, strip: card.hasPrefix("2"))
    }

    private mutating func hide(_ card: String) {
        guard let desk, cards.remove(card) != nil, let state = state(String(card.suffix(1))) else { return }
        desk.close(state, isCard: true, strip: card.hasPrefix("2"))
    }

    /// The owner closes the page, and often goes to Needs You.
    private mutating func leave(to name: String) {
        closeCloserLook()
        cards.forEach { hide($0) }
        isPageOpen = false
        if needsYou == nil { desk = nil }
        if needsYou == nil, Int.random(in: 0..<4, using: &dice) > 0 { openNeedsYou(name) }
    }

    private mutating func openCloserLook(_ name: String) {
        guard isPageOpen, let desk, let state = state(name) else { return }
        if alone == name { alone = nil }
        closerLook = name
        desk.open(state, isCard: false)
        refresh(name)
    }

    mutating func closeCloserLook() {
        guard let name = closerLook, let desk, let state = state(name) else { return }
        desk.close(state, isCard: false)
        closerLook = nil
        follow()
    }

    private mutating func openNeedsYou(_ name: String) {
        let desk = useDesk()
        guard let state = state(name) else { return }
        world.readLists()
        (needsYou, heard, alone) = (name, state.changes, views(of: name).isEmpty ? name : nil)
        desk.open(state, isCard: false)
        refresh(name)
    }

    /// An acknowledged receipt leaves this Mac at once, so nobody is faster than that.
    mutating func closeNeedsYou() {
        guard let name = needsYou, let desk, let state = state(name), !world.acknowledging.contains(name) else { return }
        desk.close(state, isCard: false) { [world] in world.readLists() }
        needsYou = nil
        if !isPageOpen { self.desk = nil }
    }

    /// A form reads as `OwnerMediaView` does.
    private func refresh(_ name: String) {
        guard let desk, let state = state(name) else { return }
        world.forms[name, default: 0] += 1
        Task { [world] in
            try? await desk.refresh(state)
            world.forms[name, default: 0] -= 1
        }
    }

    /// Something changed at the server, and the page hears of it. A page that opens reads its round and says so too.
    mutating func follow() {
        guard isPageOpen else { return }
        for name in names { due[name] = version(name) }
        desk?.follow()
    }

    private func version(_ name: String) -> (item: Int, context: Int) { (world.items[name]?.version ?? 0, world.context) }
    func state(_ name: String) -> MediaCardState? { (try? MediaDeskWorld.entry(name)).flatMap { (desk ?? last)?.state($0) } }

    private func views(of name: String) -> [MediaDeskView] {
        var list: [MediaDeskView] = []
        if cards.contains("0" + name) || cards.contains("1" + name) { list += [.card, .group] }
        if cards.contains("2" + name) { list.append(.shared) }
        if closerLook == name { list.append(.closerLook) }
        if needsYou == name { list.append(.needsYou) }
        return list
    }

    // MARK: Events

    mutating func step() async throws {
        // Needs You without the page is a visit of its own, so it lasts longer and most steps are on its item.
        let visited = isPageOpen ? nil : needsYou, isElsewhere = visited == nil || Int.random(in: 0..<3, using: &dice) == 0
        let name = isElsewhere ? names.randomElement(using: &dice) ?? "a" : visited ?? "a", event = Int.random(in: 0..<37, using: &dice)
        count += 1
        log.append("\(count): event \(event) on \(name)")
        remember()
        if !isPageOpen, Int.random(in: 0..<(visited == nil ? 3 : 15), using: &dice) == 0 { enter() }
        let pressed = presses.count
        act(event, name)
        if presses.count > pressed, needsYou == name, Int.random(in: 0..<4, using: &dice) == 0 { await goBack() }
        await arrive(event == 29 ? .max : Int.random(in: 0..<6, using: &dice))
    }

    /// The owner leaves the form as soon as it is busy.
    private mutating func goBack() async {
        for _ in 0..<5 { await Task.yield() }
        closeNeedsYou()
    }

    private mutating func act(_ event: Int, _ name: String) {
        switch event {
        case 0..<7: enter(name, picks: false)
        case 7..<11: enter(name, picks: true)
        case 11..<17: press(name)
        case 17..<23: changeWorld(event - 17, name)
        case 23..<29: changeViews(event - 23, name)
        case 34...: // Reload, a page crash, or a new selection beside a still-open native card.
            hide("2" + name)
            if event != 35 { show("2" + name) }
        case 30...33: pressAnotherButton(event - 30, name)
        default: break
        }
    }

    private func changeWorld(_ event: Int, _ name: String) {
        switch event {
        case 0: world.suggest(name, count)
        case 1: world.replace(name)
        case 2: world.changeContext()
        case 3: world.failsReads.toggle()
        case 4: world.failsWrites.toggle()
        default: world.answerAll()
        }
    }

    private mutating func changeViews(_ event: Int, _ name: String) {
        switch event {
        case 0: follow()
        case 1: if closerLook == nil { openCloserLook(name) } else { closeCloserLook() }
        case 2, 3: if cards.contains("\(event - 2)\(name)") { hide("\(event - 2)\(name)") } else { show("\(event - 2)\(name)") }
        case 4: if needsYou == nil { openNeedsYou(name) } else { closeNeedsYou() }
        default: if isPageOpen { leave(to: name) } else { enter() }
        }
    }

    private func pressAnotherButton(_ event: Int, _ name: String) {
        guard let desk, let state = state(name), let review = state.review, let view = views(of: name).first else { return }
        switch event {
        case 0: decide(name) { await desk.retry(on: review, Set(review.evidence), in: state) }
        case 1: if view == .card, let flag = review.suggestion, flag.isFlag { desk.clear(flag, in: state) }
        case 2: if view != .card { refresh(name) }
        default: acknowledge(name, state)
        }
    }

    func acknowledge(_ name: String, _ state: MediaCardState) {
        world.acknowledging.insert(name)
        Task { [world, desk] in
            await desk?.settle(state)
            world.acknowledging.remove(name)
        }
    }

    /// The owner writes or picks in one of the views, now and then what the agent suggests. The view must show it at once.
    private mutating func enter(_ name: String, picks: Bool) {
        guard let state = state(name), let review = state.review, let view = views(of: name).randomElement(using: &dice), offers(view, state) else { return }
        let part = picks ? \MediaDeskFace.pick : \.note, text = picks ? pick(name) : words(review.suggestion?.note)
        guard Self.face(view, state)[keyPath: part] != text else { return }
        if picks { pick(text, on: view, state) } else { write(text, on: view, state) }
        log.append("   entered “\(text)” in \(view)")
        let face = Self.face(view, state)
        if face[keyPath: part] != text { faults.append("\(name) shows \(face) in \(view) after the owner entered “\(text)”") }
    }

    private mutating func pick(_ name: String) -> String { ["c0-\(name)", "c1-\(name)", "c0-\(name)", "c1-\(name)", ""].randomElement(using: &dice) ?? "" }

    private mutating func words(_ advice: String?) -> String {
        if isSharp, Int.random(in: 0..<3, using: &dice) == 0, let advice { return advice }
        return count % 7 == 0 ? "" : "Mine \(count)."
    }

    private mutating func pick(_ candidate: String, on view: MediaDeskView, _ state: MediaCardState) {
        if view == .card { desk?.choose(candidate, in: state) } else { desk?.chooseOwn(candidate, in: state, replacingAdvice: view == .shared) }
        owners[state.entry.id.id]?.picks(candidate, on: view)
    }

    private mutating func write(_ text: String, on view: MediaDeskView, _ state: MediaCardState) {
        if view == .card { desk?.type(text, in: state) } else { desk?.typeOwn(text, in: state, replacingAdvice: view == .shared) }
        owners[state.entry.id.id]?.writes(text, on: view)
    }

    /// Whether the view has boxes and buttons for a decision now.
    private func offers(_ view: MediaDeskView, _ state: MediaCardState) -> Bool { (view == .card || view == .shared) ? !state.decision.isUnknown : state.decision == .none }

    // MARK: What a view shows and signs

    static func face(_ view: MediaDeskView, _ state: MediaCardState) -> MediaDeskFace {
        (view == .card || view == .shared) ? .init(note: state.text, pick: state.pick.value) : .init(note: state.note.own, pick: state.pick.own)
    }

    static func choice(_ disposition: String, _ view: MediaDeskView, _ state: MediaCardState) -> MediaDecisionConfirmation {
        if view == .shared {
            var choice = state.choice(disposition)
            if state.note.isOwn || state.pick.isOwn { choice.suggestion = nil }
            return choice
        }
        return view == .card ? state.choice(disposition) :
            .init(disposition: disposition, note: state.note.own, winner: state.pick.own.isEmpty ? nil : state.pick.own)
    }

    /// What the views show now. A view can be one step behind, so one press in three uses what it showed before.
    private mutating func remember() {
        for name in names {
            for view in MediaDeskView.allCases where Int.random(in: 0..<3, using: &dice) > 0 {
                guard views(of: name).contains(view), let state = state(name), let review = state.review, !state.isBusy, offers(view, state)
                else { shown[view.rawValue + name] = nil; continue }
                shown[view.rawValue + name] = Shown(review: review, choices: Self.dispositions.map { Self.choice($0, view, state) })
            }
        }
    }

    private mutating func press(_ name: String) {
        if let state = state(name), state.decision.isReceipt { return acknowledge(name, state) }
        guard let desk, let state = state(name), let view = views(of: name).randomElement(using: &dice), let shown = shown[view.rawValue + name],
              let choice = shown.choices.randomElement(using: &dice) else { return }
        let all = Set(shown.review.evidence)
        guard MediaDecisionStep.decision(shown.review, inspected: all, choice: choice) == nil else { return }
        world.fate = Int.random(in: 0..<2, using: &dice) == 0 ? .recorded : MediaDeskWorld.Fate.allCases.randomElement(using: &dice) ?? .recorded
        presses.append(.init(item: name, target: shown.review.targetID, choice: choice))
        log.append("   pressed \(choice) in \(view), fate \(world.fate)")
        decide(name) { await desk.decide(choice, on: shown.review, all, in: state) }
    }

    /// A refused press gives a reason.
    private func decide(_ name: String, _ work: @escaping @MainActor () async -> Void) {
        guard let state = state(name) else { return }
        Task { [world] in
            let refusals = world.refusals[name]
            await work()
            if world.refusals[name] != refusals, state.issue == nil { world.silent += 1 }
        }
    }
}
