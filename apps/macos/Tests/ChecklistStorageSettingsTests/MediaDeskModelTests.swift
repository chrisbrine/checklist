import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-824: random orders of everything that can happen to the items of a round, against what the owner did and saw.
/// Every view shows what the owner entered and signs what it shows. No text is lost, nothing is stuck, and no list keeps an old row.
@MainActor
final class MediaDeskModelTests: XCTestCase {
    func testNoOrderOfEventsLosesTextSignsAnythingUnseenOrLeavesACardStuck() async throws {
        for seed in 1...UInt64(ProcessInfo.processInfo.environment["CHECKLIST_DESK_RUNS"].flatMap(Int.init) ?? 300) {
            var run = try MediaDeskRun(seed: seed)
            for _ in 0..<45 where run.faults.isEmpty { try await run.step() }
            if run.faults.isEmpty { try await run.finish() }
            if !run.faults.isEmpty { return XCTFail("Seed \(seed): \(run.faults)\n\(run.log.suffix(60).joined(separator: "\n"))") }
        }
    }

    private func rest() async { for _ in 0..<60 { await Task.yield() } }

    /// A card on a page that has read its item. From now on every answer waits.
    private func openCard() async throws -> (world: MediaDeskWorld, desk: MediaRoundDesk, state: MediaCardState) {
        let world = MediaDeskWorld(), desk = MediaRoundDesk(world), state = desk.state(try MediaDeskWorld.entry("a"))
        world.isOpen = true
        desk.open(state, isCard: true)
        await rest()
        world.isOpen = false
        return (world, desk, state)
    }

    /// Something changes while a card reads, after its answer was written. The card reads once more.
    func testAChangeDuringAReadIsReadToo() async throws {
        let (world, desk, state) = try await openCard()
        desk.follow()
        for _ in 0..<10 where world.waiting < 2 { await rest(); if world.waiting == 1 { world.letThrough(0) } }
        XCTAssertEqual(world.waiting, 2, "The round and the item are being read")
        world.replace("a")
        world.changeContext()
        desk.follow()
        world.isOpen = true
        for _ in 0..<20 where world.waiting > 0 { world.letThrough(0); await rest() }
        XCTAssertEqual(state.review?.version, try world.review("a").version)
        XCTAssertEqual(world.mostReads, 1)
    }

    /// A form reads beside the card, and its older answer comes last. It does not replace the newer one.
    func testAnOlderAnswerNeverReplacesANewerOne() async throws {
        let (world, desk, state) = try await openCard()
        let form = Task { try await desk.load(state) }
        await rest()
        XCTAssertEqual(world.waiting, 2, "The form reads")
        world.replace("a")
        world.changeContext()
        world.isOpen = true
        desk.follow()
        await rest()
        let current = try world.review("a").version
        XCTAssertEqual(state.review?.version, current)
        while world.waiting > 0 { world.letThrough(0) }
        try await form.value
        XCTAssertEqual(state.review?.version, current)
    }

    /// While the outcome of a decision is open, no other one goes out, also not from a visit that has not looked for it yet.
    func testAnOpenDecisionHoldsUpTheNext() async throws {
        let world = MediaDeskWorld(), entry = try MediaDeskWorld.entry("a"), review = try world.review("a")
        let choice = MediaDecisionConfirmation(disposition: "needs_look", note: "Look.", winner: nil)
        (world.isOpen, world.fate) = (true, .late)
        for desk in [MediaRoundDesk(world), MediaRoundDesk(world)] {
            let state = desk.state(entry)
            for _ in 0..<2 {
                await desk.decide(choice, on: review, Set(review.evidence), in: state)
                XCTAssertTrue(state.decision.isUnknown)
            }
        }
        XCTAssertEqual(world.openLinks, 1)
        world.answerAll()
        XCTAssertEqual(world.signed.count, 1)
    }

    /// The reply comes late and says no. The item is free again, says that the press did not count, and the lists hear of it.
    func testALateRefusalSaysSo() async throws {
        let world = MediaDeskWorld(), desk = MediaRoundDesk(world), state = desk.state(try MediaDeskWorld.entry("a"))
        (world.isOpen, world.fate) = (true, .refusedLater)
        desk.open(state, isCard: false)
        try await desk.refresh(state)
        let review = try XCTUnwrap(state.review)
        await desk.decide(.init(disposition: "needs_look", note: "Look.", winner: nil), on: review, Set(review.evidence), in: state)
        XCTAssertTrue(state.decision.isUnknown)
        XCTAssertEqual(state.changes, 0)
        world.answerAll()
        try await desk.refresh(state)
        XCTAssertEqual(state.decision, .none)
        XCTAssertEqual(state.problems, ["The item changed, so your last press did not count."])
        XCTAssertEqual(state.changes, 1)
        XCTAssertTrue(world.signed.isEmpty)
    }

    /// CL-883: the round closed or changed before the decision arrived. The owner reads why, and the note and the pick stay.
    func testARefusedRoundSaysWhyAndKeepsTheNoteAndThePick() async throws {
        let sentences = [
            "MEDIA_ROUND_CLOSED": "This review round is not open, so your last press changed nothing. Refresh to see the round.",
            "MEDIA_MANIFEST_CHANGED": "The target changed. Refresh and inspect the current version.",
        ]
        for (code, sentence) in sentences {
            let world = MediaDeskWorld(), desk = MediaRoundDesk(world), state = desk.state(try MediaDeskWorld.entry("a"))
            (world.isOpen, world.fate, world.refusal) = (true, .refused, .refused(status: 409, code: code))
            desk.open(state, isCard: false)
            try await desk.refresh(state)
            desk.typeOwn("Look.", in: state)
            desk.chooseOwn("c1-a", in: state)
            await rest()
            let review = try XCTUnwrap(state.review), choice = MediaDecisionConfirmation(disposition: "accepted", note: "Look.", winner: "c1-a")
            await desk.decide(choice, on: review, Set(review.evidence), in: state)
            XCTAssertEqual(state.problems, [sentence], code)
            XCTAssertEqual(state.decision, .none, code)
            XCTAssertEqual([state.note.own, state.pick.own], ["Look.", "c1-a"], code)
            XCTAssertEqual(world.kept[state.id]?["note"].string, "Look.", code)
            XCTAssertEqual(world.kept[state.id]?["winner_id"].string, "c1-a", code)
            XCTAssertTrue(world.signed.isEmpty, code)
        }
    }

    /// Opens an item in a world where the first decision is lost and keeps the owner's note.
    private func openLostItem() async throws -> (MediaDeskWorld, MediaRoundDesk, MediaCardState, MediaReview) {
        let world = MediaDeskWorld(), desk = MediaRoundDesk(world), state = desk.state(try MediaDeskWorld.entry("a"))
        (world.isOpen, world.fate) = (true, .lost)
        desk.open(state, isCard: false)
        try await desk.refresh(state)
        desk.typeOwn("Look.", in: state)
        let review = try XCTUnwrap(state.review)
        await desk.decide(.init(disposition: "needs_look", note: "Look.", winner: nil), on: review, Set(review.evidence), in: state)
        return (world, desk, state, review)
    }

    /// CL-833: the decision never reached the server. The item waits until the round moves on. Then it says so, keeps the owner's note and takes a decision again.
    func testALostDecisionFreesTheItemWhenTheRoundMovesOn() async throws {
        let (world, desk, state, _) = try await openLostItem()
        XCTAssertEqual(world.signed.count, 0)
        try await desk.refresh(state)
        XCTAssertTrue(state.decision.isUnknown)
        (world.fate, _) = (.recorded, world.changeContext())
        try await desk.refresh(state)
        XCTAssertEqual(state.decision, .none)
        XCTAssertEqual(state.problems, [ownerIssue(MediaDecisionIssue.neverArrived)])
        XCTAssertEqual([state.note.own, String(state.changes)], ["Look.", "1"])
        let next = try XCTUnwrap(state.review)
        await desk.decide(.init(disposition: "needs_look", note: "Look.", winner: nil), on: next, Set(next.evidence), in: state)
        XCTAssertEqual(world.signed.count, 1)
        XCTAssertTrue(state.decision.isReceipt)
    }

    /// CL-856: retrying a lost decision after the round moved on checks the receipt by itself and frees the item.
    func testRetryAfterChangeChecksReceiptByItself() async throws {
        let (world, desk, state, review) = try await openLostItem()
        XCTAssertTrue(state.decision.isUnknown)
        world.changeContext()
        await desk.retry(on: review, Set(review.evidence), in: state)
        XCTAssertEqual(state.decision, .none)
        XCTAssertEqual(state.problems, [ownerIssue(MediaDecisionIssue.neverArrived)])
        XCTAssertEqual([state.note.own, String(state.changes)], ["Look.", "1"])
    }
}

/// Time and checks of a run.
extension MediaDeskRun {
    /// Some answers arrive, in any order.
    mutating func arrive(_ answers: Int) async {
        guard isSharp || answers == .max else {
            for _ in 0..<answers {
                if world.waiting > 0 { world.letThrough(Int.random(in: 0..<1_000, using: &dice)) }
                for _ in 0..<Int.random(in: 0..<8, using: &dice) { await Task.yield() }
            }
            return catchUp()
        }
        await rest()
        var left = answers
        while left > 0, world.waiting > 0, faults.isEmpty {
            world.letThrough(Int.random(in: 0..<1_000, using: &dice))
            await rest()
            left -= 1
        }
    }

    /// Waits until nothing moves without another answer.
    private mutating func rest() async {
        for _ in 0..<20 { await Task.yield() }
        catchUp()
    }

    private mutating func catchUp() {
        for reply in world.replies[replies...] { owners[reply.item]?.signed(reply.choice) }
        replies = world.replies.count
        for name in names {
            guard let state = state(name), let review = state.review else { continue }
            owners[name]?.sees(review)
            if isSharp { compare(name, state) }
        }
        if isSharp { checkList() }
        if world.mostReads > 1 { faults.append("\(world.mostReads) reads of one item at a time") }
        if world.silent > 0 { faults.append("A refused press gave no reason") }
    }

    /// Each view shows what the owner's steps lead to, and would sign exactly that.
    private mutating func compare(_ name: String, _ state: MediaCardState) {
        guard let owner = owners[name] else { return }
        for view in MediaDeskView.allCases {
            let face = Self.face(view, state)
            if face != owner.face(view) { faults.append("\(name) shows \(face) in \(view) instead of \(owner.face(view))") }
            for disposition in Self.dispositions where Self.choice(disposition, view, state) != owner.choice(disposition, on: view) {
                faults.append("\(name) would sign \(Self.choice(disposition, view, state)) in \(view) instead of \(owner.choice(disposition, on: view))")
            }
        }
        checkAge(name, state)
    }

    /// A card in view shows at least what stood there when it was told to read, as soon as nothing is under way.
    private mutating func checkAge(_ name: String, _ state: MediaCardState) {
        guard world.waiting == 0, cards.contains(where: { $0.hasSuffix(name) }), state.outdated == nil, let due = due[name], isOlder(state, than: due) else { return }
        faults.append("\(name) forgot a change")
    }

    private func isOlder(_ state: MediaCardState, than due: (item: Int, context: Int)) -> Bool {
        let context = state.review?.contextToken.split(separator: "-").last.flatMap { Int($0) } ?? -1
        return Int(state.review?.item["version"].integer ?? -1) < due.item || context < due.context
    }

    /// The lists around Needs You hear of each change while the form is open, and of a decision that ends after it.
    /// They can show a receipt as long as the form itself says that the decision is pending.
    private mutating func checkList() {
        guard let name = alone else { return }
        let state = state(name)
        if needsYou == name, let state, state.changes != heard {
            heard = state.changes
            world.readLists()
        }
        if world.waiting == 0, state?.decision.isUnknown != true, world.isOldRow(name) { faults.append("A list still shows \(name)") }
    }

    /// The server works again, the page is open, and one change arrives.
    mutating func finish() async throws {
        (world.failsReads, world.failsWrites) = (false, false)
        await drain()
        for name in names { if let state = state(name) { checkAge(name, state) } }
        world.answerAll()
        // A lost decision has its way out when the round moves on.
        world.changeContext()
        closeCloserLook()
        closeNeedsYou()
        if !isPageOpen { enter() }
        names.forEach { show("0" + $0) }
        follow()
        await drain()
        // A shared view needs an explicit acknowledgment before the journal can be empty.
        for name in names { if let state = state(name), state.decision.isReceipt { acknowledge(name, state) } }
        await drain()
        for name in names { try check(name) }
        for name in names where faults.isEmpty { try await decideOnceMore(name) }
    }

    /// Everything arrives.
    private mutating func drain() async {
        if isSharp { return await arrive(.max) }
        world.isOpen = true
        var quiet = 0
        while quiet < 60 {
            quiet = world.waiting > 0 ? 0 : quiet + 1
            while world.waiting > 0 { world.letThrough(0) }
            await Task.yield()
        }
        catchUp()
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

    /// The box and this Mac hold what the owner entered last, unless it is signed.
    private mutating func checkText(_ name: String, _ state: MediaCardState) {
        let own = state.note.own, pick = state.pick.own, kept = world.kept[name.opaqueID], text = owners[name]?.note ?? ""
        if own != text { faults.append("\(name) shows “\(own)” of the owner instead of “\(text)”") }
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
        let before = world.signed.count, text = "Last of \(name)."
        world.fate = .recorded
        desk.type(text, in: state)
        owners[name]?.writes(text, on: .card)
        await drain()
        let choice = state.choice("needs_look")
        Task { await desk.decide(choice, on: review, Set(review.evidence), in: state) }
        await drain()
        if world.signed.count != before + 1 || world.signed.last?.choice.note != text || !state.note.own.isEmpty || state.review?.item["decision"] == .null {
            faults.append("\(name) did not take another decision: \(state.decision), \(state.problems), “\(state.note.own)”")
        }
    }
}
