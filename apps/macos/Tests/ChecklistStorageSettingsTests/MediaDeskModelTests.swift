import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-824: random orders of everything that can happen to the cards of a round, against what the owner typed and saw.
/// No typed text is lost, nothing is signed that the pressed view did not show, and no card is stuck.
@MainActor
final class MediaDeskModelTests: XCTestCase {
    func testNoOrderOfEventsLosesTextSignsAnythingUnseenOrLeavesACardStuck() async throws {
        for seed in 1...UInt64(ProcessInfo.processInfo.environment["CHECKLIST_DESK_RUNS"].flatMap(Int.init) ?? 300) {
            var run = try MediaDeskRun(seed: seed)
            for _ in 0..<45 { try await run.step() }
            try await run.finish()
            if !run.faults.isEmpty { return XCTFail("Seed \(seed): \(run.faults)\n\(run.log.suffix(60).joined(separator: "\n"))") }
        }
    }
}

/// The owner's side of one random run: two windows with three cards each, Closer look, and what the owner did.
@MainActor private struct MediaDeskRun {
    private struct Dice: RandomNumberGenerator {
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
        let review: MediaReview
        let choices: [String: MediaDecisionConfirmation]
    }

    private let world = MediaDeskWorld(), names = ["a", "b", "c"]
    private var dice: Dice, count = 0
    private var desk: MediaRoundDesk?
    private weak var last: MediaRoundDesk?
    private var cards = Set<String>(), sheet: String?
    private var typed: [String: String] = [:], shown: [String: Shown] = [:], presses: [MediaDeskWorld.Signed] = []
    private(set) var faults: [String] = [], log: [String] = []

    init(seed: UInt64) throws {
        dice = Dice(state: seed)
        for name in names where Bool.random(using: &dice) { world.suggest(name, Int.random(in: 0..<6, using: &dice)) }
        enter()
    }

    // MARK: The windows

    private mutating func enter() {
        let desk = last ?? MediaRoundDesk(world)
        (self.desk, last) = (desk, desk)
        for window in 0..<2 { for name in names { show("\(window)\(name)") } }
    }

    private mutating func show(_ card: String) {
        guard let desk, cards.insert(card).inserted, let state = state(String(card.suffix(1))) else { return }
        desk.open(state, isCard: true)
    }

    private mutating func hide(_ card: String) {
        guard let desk, cards.remove(card) != nil, let state = state(String(card.suffix(1))) else { return }
        desk.close(state, isCard: true)
    }

    private mutating func leave() {
        closeSheet()
        cards.forEach { hide($0) }
        (desk, shown) = (nil, [:])
    }

    private mutating func openSheet(_ name: String) {
        guard sheet == nil, let desk, let state = state(name) else { return }
        sheet = name
        desk.open(state, isCard: false)
        Task { try? await desk.refresh(state) }
    }

    private mutating func closeSheet() {
        guard let name = sheet, let desk, let state = state(name) else { return }
        desk.close(state, isCard: false)
        sheet = nil
        desk.follow()
    }

    private func state(_ name: String) -> MediaCardState? { (try? MediaDeskWorld.entry(name)).flatMap { desk?.state($0) } }

    // MARK: Events

    mutating func step() async throws {
        let name = names.randomElement(using: &dice) ?? "a", event = Int.random(in: 0..<26, using: &dice)
        count += 1
        log.append("\(count): event \(event) on \(name)")
        remember()
        if desk == nil, Bool.random(using: &dice) { enter() }
        switch event {
        case 0..<7: write(event, name)
        case 7..<11: press(name)
        case 11: if let sheet { pressInSheet(sheet) }
        case 12..<18: changeWorld(event, name)
        case 18..<23: changeViews(event, name)
        default: if let state = state(name) { pressAnotherButton(event, state) }
        }
        await settle(Int.random(in: 0..<6, using: &dice))
    }

    private mutating func write(_ event: Int, _ name: String) {
        switch event {
        case 5: if sheet == name { type(name, own: "Sheet \(count).") }
        case 6: if let state = state(name), state.review != nil { desk?.choose("c\(count % 2)-\(name)", in: state) }
        default: type(name)
        }
    }

    private func changeWorld(_ event: Int, _ name: String) {
        switch event {
        case 12: world.suggest(name, count)
        case 13: world.replace(name)
        case 14: world.changeContext()
        case 15: world.failsReads.toggle()
        case 16: world.failsWrites.toggle()
        default: world.answerAll()
        }
    }

    private mutating func changeViews(_ event: Int, _ name: String) {
        switch event {
        case 18: desk?.follow()
        case 20: if sheet == nil { openSheet(name) } else { closeSheet() }
        case 21: if cards.contains("0" + name) { hide("0" + name) } else { show("0" + name) }
        default: if desk == nil { enter() } else { leave() }
        }
    }

    private func pressAnotherButton(_ event: Int, _ state: MediaCardState) {
        guard let desk, let review = state.review else { return }
        switch event {
        case 23: Task { await desk.retry(on: review, Set(review.evidence), in: state) }
        case 24: if let flag = review.suggestion, flag.isFlag { desk.clear(flag, in: state) }
        default: Task { await desk.settle(state) }
        }
    }

    private mutating func type(_ name: String, own: String? = nil) {
        guard let desk, let state = state(name), state.review != nil, own != nil || cards.contains(where: { $0.hasSuffix(name) }) else { return }
        let text = own ?? (count % 7 == 0 ? "" : "Mine \(count).")
        typed[name] = text
        if own == nil { desk.type(text, in: state) } else { desk.typeOwn(text, in: state) }
        log.append("   typed “\(text)”")
    }

    /// What the cards show now. A view can be one step behind, so one press in three uses what it showed before.
    private mutating func remember() {
        for name in names where Int.random(in: 0..<3, using: &dice) > 0 {
            guard let state = state(name), let review = state.review, !state.isBusy, !state.decision.isUnknown else { shown[name] = nil; continue }
            let choices = ["accepted", "changes_requested", "needs_look"].map { ($0, state.choice($0)) }
            shown[name] = Shown(review: review, choices: Dictionary(uniqueKeysWithValues: choices))
        }
    }

    private mutating func press(_ name: String) {
        guard let state = state(name), let view = shown[name], cards.contains(where: { $0.hasSuffix(name) }),
              let disposition = ["accepted", "changes_requested", "needs_look"].randomElement(using: &dice), let choice = view.choices[disposition] else { return }
        send(choice, view.review, state)
    }

    private mutating func pressInSheet(_ name: String) {
        guard let state = state(name), let review = state.review, case .none = state.decision,
              let disposition = ["accepted", "needs_look"].randomElement(using: &dice) else { return }
        send(.init(disposition: disposition, note: state.note.own, winner: state.pick.own.isEmpty ? nil : state.pick.own), review, state)
    }

    private mutating func send(_ choice: MediaDecisionConfirmation, _ review: MediaReview, _ state: MediaCardState) {
        let all = Set(review.evidence)
        guard MediaDecisionStep.decision(review, inspected: all, choice: choice) == nil else { return }
        world.fate = Int.random(in: 0..<2, using: &dice) == 0 ? .recorded : MediaDeskWorld.Fate.allCases.randomElement(using: &dice) ?? .recorded
        presses.append(.init(item: state.entry.id.id, target: review.targetID, choice: choice))
        log.append("   pressed \(choice), fate \(world.fate)")
        Task { [desk] in await desk?.decide(choice, on: review, all, in: state) }
    }

    // MARK: Time

    /// Some answers arrive, in any order.
    private mutating func settle(_ answers: Int) async {
        for _ in 0..<answers {
            if world.waiting > 0 { world.letThrough(Int.random(in: 0..<1_000, using: &dice)) }
            for _ in 0..<Int.random(in: 0..<8, using: &dice) { await Task.yield() }
        }
    }

    private func drain() async {
        world.isOpen = true
        var quiet = 0
        while quiet < 60 {
            quiet = world.waiting > 0 ? 0 : quiet + 1
            while world.waiting > 0 { world.letThrough(0) }
            await Task.yield()
        }
    }

    // MARK: The end of a run

    /// The server works again, the page is open, and one change arrives.
    mutating func finish() async throws {
        (world.failsReads, world.failsWrites) = (false, false)
        await drain()
        world.answerAll()
        if desk == nil { enter() } else { closeSheet(); names.forEach { show("0" + $0) } }
        desk?.follow()
        await drain()
        for name in names { try check(name) }
        for name in names where faults.isEmpty { try await decideOnceMore(name) }
    }

    private mutating func check(_ name: String) throws {
        guard let state = state(name) else { return }
        let current = try world.review(name)
        if state.review?.version != current.version || state.review?.suggestion != current.suggestion { faults.append("\(name) is old") }
        if state.isBusy || state.decision.isUnknown || !state.problems.filter({ $0 != state.issue }).isEmpty || world.openLinks > 0 {
            faults.append("\(name) is stuck: \(state.decision), \(state.problems)")
        }
        checkText(name, state)
        checkSignatures()
    }

    /// The box and this Mac hold what the owner typed last, unless it is signed.
    private mutating func checkText(_ name: String, _ state: MediaCardState) {
        let own = state.note.own, text = typed[name] ?? "", kept = world.kept[name.opaqueID], pick = state.pick.own
        let isSigned = world.signed.contains { $0.item == name && !text.isBlank && $0.choice.note.trimmed == text }
        if own != (isSigned ? "" : text) { faults.append("\(name) shows “\(own)” of the owner after “\(text)” was typed, signed \(isSigned)") }
        if (kept?["note"].string ?? "") != own || !pick.isEmpty && kept?["winner_id"].string != pick {
            faults.append("\(name) keeps \(String(describing: kept)) instead of “\(own)” and “\(pick)”")
        }
    }

    private mutating func checkSignatures() {
        var left = presses
        for signed in world.signed {
            guard let place = left.firstIndex(of: signed) else { faults.append("Signed without a press that showed it: \(signed)"); continue }
            left.remove(at: place)
        }
    }

    /// A card that is not stuck takes the next decision, and its text goes with it.
    private mutating func decideOnceMore(_ name: String) async throws {
        guard let state = state(name), let review = state.review, let desk else { return }
        let before = world.signed.count
        world.fate = .recorded
        type(name, own: "Last of \(name).")
        await drain()
        let choice = state.choice("needs_look")
        Task { await desk.decide(choice, on: review, Set(review.evidence), in: state) }
        await drain()
        if world.signed.count != before + 1 || world.signed.last?.choice.note != "Last of \(name)." || !state.note.own.isEmpty || state.review?.item["decision"] == .null {
            faults.append("\(name) did not take another decision: \(state.decision), \(state.problems), “\(state.note.own)”")
        }
    }
}
