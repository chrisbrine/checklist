import ChecklistTestFixtures
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

/// A small server and a small journal for the desk of a round. Every answer waits until the test lets it through.
@MainActor final class MediaDeskWorld: MediaDeskPort {
    struct Item {
        var target = 0, revision = 3
        /// Counts what changed at the item, also on this side of a decision.
        var version = 0
        var suggestion: (id: String, disposition: String, note: String, winner: String)?
        var decision: MediaDecisionConfirmation?
    }

    /// What happens to a decision that arrives at the server.
    enum Fate: CaseIterable { case recorded, replyLost, late, lost, refusedLater, refused, ended, offline }
    /// How the server refuses a decision under `Fate.refused`.
    var refusal = ClientError.refused(status: 403, code: "FORBIDDEN")

    struct Signed: Equatable {
        let item: String, target: String
        let choice: MediaDecisionConfirmation
    }

    private struct Link {
        let sent: MediaSentDecision, signed: Signed
        /// Whether the reply is recorded or refused. Nil while it is open.
        var isRecorded: Bool?
        /// Where the item and the round stood when a decision set out that never reached the server.
        var lostAt: [Int]?
    }

    var items = ["a": Item(), "b": Item(), "c": Item()]
    var fate = Fate.recorded, failsReads = false, failsWrites = false
    /// What reached the server and was recorded, in this order.
    private(set) var signed: [Signed] = []
    /// The final replies that arrived here, and how many decisions of an item were refused before they were recorded.
    private(set) var replies: [Signed] = [], refusals: [String: Int] = [:]
    /// The Needs You lists as they were read last: the receipts under Answered, and the items that wait.
    private(set) var answered = Set<String>(), open = Set<String>()
    /// The forms that read an item now, and the most reads of one item at a time beside theirs.
    var forms: [String: Int] = [:]
    /// The items whose receipt the owner acknowledges now, and the refused presses that gave no reason.
    var acknowledging = Set<String>(), silent = 0
    private(set) var mostReads = 0
    private var reads: [String: Int] = [:], questions = 0, answers = 0
    private(set) var kept: [OpaqueID: WatchValue] = [:]
    private(set) var context = 0
    private var links: [String: Link] = [:], commands = 0
    private var gates: [CheckedContinuation<Void, Never>] = []

    var waiting: Int { gates.count }
    var openLinks: Int { links.count }
    var isOpen = false

    private func gate() async { if !isOpen { await withCheckedContinuation { gates.append($0) } } }
    func letThrough(_ place: Int) { gates.remove(at: place % gates.count).resume() }

    /// A list reads what stands in the journal and at the server now.
    func readLists() {
        (answered, open) = (Set(links.keys), Set(items.filter { $0.value.decision == nil }.keys))
    }

    /// Whether a list still shows a receipt that is gone, or an item as waiting after its decision arrived here.
    func isOldRow(_ item: String) -> Bool {
        let isDecided = items[item]?.decision != nil && replies.contains { $0.item == item && $0.target == target(item) }
        return answered.contains(item) && links[item] == nil || open.contains(item) && isDecided
    }

    private func place(_ item: String) -> [Int] { [items[item]?.revision ?? 0, context] }
    private func target(_ item: String) -> String { "target-\(item)-\(items[item]?.target ?? 0)" }

    // MARK: Events

    func suggest(_ item: String, _ number: Int) {
        items[item]?.suggestion = ("suggestion-\(number)", ["accepted", "needs_look", "changes_requested"][number % 3], "Advice \(number).", "c\(number % 2)-\(item)")
        items[item]?.version += 1
    }

    func replace(_ item: String) {
        guard let old = items[item] else { return }
        items[item] = Item(target: old.target + 1, revision: old.revision + 1, version: old.version + 1)
    }

    func changeContext() { context += 1 }

    /// The open replies arrive.
    func answerAll() {
        for (item, link) in links where link.isRecorded == nil && link.lostAt == nil { links[item]?.isRecorded = link.sent.id.hasSuffix("refused") ? false : true }
        for link in links.values where link.isRecorded == true && !signed.contains(link.signed) { record(link.signed) }
    }

    private func record(_ decision: Signed) {
        signed.append(decision)
        items[decision.item]?.decision = decision.choice
        items[decision.item]?.revision += 1
        items[decision.item]?.version += 1
        items[decision.item]?.suggestion = nil
    }

    // MARK: The port

    func scope() async throws -> InstallationScope? { nil }

    /// Every second answer is written when the question arrives, and it can be old when it gets here.
    private func answer(_ write: () throws -> WatchValue) async throws -> WatchValue {
        questions += 1
        let early = questions % 2 == 0 ? try write() : nil
        await gate()
        if failsReads { throw ClientError.offline }
        return try early ?? write()
    }

    func header() async throws -> WatchValue { try await answer { try Self.header(context) } }

    func item(_ id: String) async throws -> WatchValue {
        reads[id, default: 0] += 1
        defer { reads[id, default: 0] -= 1 }
        mostReads = max(mostReads, reads[id, default: 0] - forms[id, default: 0])
        return try await answer { try wire(detail(id)) }
    }

    func notes() async throws -> [OpaqueID: WatchValue] {
        await gate()
        return kept
    }

    func save(_ row: WatchValue?, for item: OpaqueID) async throws {
        await gate()
        if failsWrites { throw ClientError.stale }
        kept[item] = row
    }

    func sent(_ entry: InboxEntry) async throws -> MediaSentDecision? {
        await gate()
        return links[entry.id.id]?.sent
    }

    func receipt(_ sent: MediaSentDecision, _ entry: InboxEntry) async throws -> OwnerResult {
        await gate()
        if failsReads { throw ClientError.offline }
        guard let link = links[entry.id.id], link.sent == sent else { throw ClientError.invalidRequest }
        if let place = link.lostAt, place != self.place(entry.id.id) {
            links[entry.id.id] = nil
            throw MediaDecisionIssue.neverArrived
        }
        guard let isRecorded = link.isRecorded else { return .pending(sent.id) }
        if isRecorded { return reply(link.signed, sent.id) }
        links[entry.id.id] = nil
        throw ClientError.refused(status: 412, code: "TARGET_CHANGED")
    }

    private func reply(_ decision: Signed, _ id: String) -> OwnerResult {
        replies.append(decision)
        return .committed(id, .object([:]))
    }

    func send(_ choice: MediaDecisionConfirmation, _ review: MediaReview, inspected: MediaInspection?, retry: String?) async throws -> OwnerResult {
        do { return try await deliver(choice, review, inspected, retry) } catch {
            refusals[review.entry.id.id, default: 0] += 1
            throw error
        }
    }

    private func deliver(_ choice: MediaDecisionConfirmation, _ review: MediaReview, _ inspected: MediaInspection?, _ retry: String?) async throws -> OwnerResult {
        let fate = fate, item = review.entry.id.id
        await gate()
        switch fate {
        case .ended: throw CancellationError()
        case .offline: throw ClientError.offline
        default: break
        }
        if let retry {
            if let place = links[item]?.lostAt {
                guard place == self.place(item) else { throw ClientError.stale }
                links[item]?.lostAt = nil
                links[item]?.isRecorded = true
            }
            answerAll()
            return try await receipt(.init(id: retry, choice: choice), review.entry)
        }
        XCTAssertNil(links[item], "A second decision went out while one was open")
        // The check before the signature: the item, its originals and the kept suggestion are still the shown ones.
        let current = try self.review(item)
        guard current.version == review.version, inspected == review.inspection, choice.suggestion == nil || current.suggestion == review.suggestion
        else { throw WatchIssue.changed }
        if fate == .refused { throw refusal }
        let decision = Signed(item: item, target: review.targetID, choice: choice), sent = accept(decision, fate)
        await gate()
        return fate == .recorded ? reply(decision, sent.id) : .pending(sent.id)
    }

    private func accept(_ decision: Signed, _ fate: Fate) -> MediaSentDecision {
        commands += 1
        let sent = MediaSentDecision(id: "command-\(commands)" + (fate == .refusedLater ? "-refused" : ""), choice: decision.choice)
        let isRecorded = fate == .recorded || fate == .replyLost
        links[decision.item] = Link(sent: sent, signed: decision, isRecorded: isRecorded ? true : nil, lostAt: fate == .lost ? place(decision.item) : nil)
        if isRecorded { record(decision) }
        return sent
    }

    func settle(_ result: OwnerResult, _ entry: InboxEntry) async throws {
        await gate()
        if links[entry.id.id]?.sent.id == result.id { links[entry.id.id] = nil }
    }

    func clear(_ flag: MediaSuggestion, _ review: MediaReview) async throws {
        await gate()
        if failsReads { throw ClientError.offline }
        guard items[review.entry.id.id]?.suggestion?.id == flag.id else { throw WatchIssue.changed }
        items[review.entry.id.id]?.suggestion = nil
        items[review.entry.id.id]?.version += 1
        context += 1
    }

    // MARK: Values

    private static var entries: [String: InboxEntry] = [:]

    static func entry(_ item: String) throws -> InboxEntry {
        if let entry = entries[item] { return entry }
        let entry = try InboxEntry(wire(["id": item, "kind": "media", "project_id": "p", "project_name": "Media", "title": item, "status": "open",
                                         "target_id": "target-0", "round_id": "round", "round_state": "open"]))
        entries[item] = entry
        return entry
    }

    func review(_ item: String) throws -> MediaReview {
        try .of(Self.entry(item), round: Self.header(context), item: wire(detail(item)), checkListedTarget: false)
    }

    private static func header(_ context: Int) throws -> WatchValue {
        try wire(["id": "round", "project_id": "p", "state": "open", "revision": 2, "observed_context_token": "context-\(context)",
                  "attention": [[String: Any]](), "manifest": ["id": "manifest", "digest": fixtureDigest], "type_revision": ["schema": [String: Any]()]])
    }

    /// `answer` tells two answers with the same content apart.
    private func detail(_ id: String) -> [String: Any] {
        answers += 1
        let item = items[id] ?? Item(), target = target(id), candidates = (0..<2).map { "c\($0)-\(id)" }
        let files = (0..<2).map { place -> [String: Any] in
            let reference = String(format: "00000000-0000-4000-8000-%04d%08d", item.target, place)
            return ["reference_id": reference, "object_id": reference, "object_version": 1, "name": "take-\(place).mp4", "size": 1,
                    "sha256": fixtureDigest, "availability": "available"]
        }
        var detail: [String: Any] = [
            "id": id, "project_id": "p", "round_id": "round", "revision": item.revision, "published": true, "originals": files,
            "version": item.version, "answer": answers,
            "disposition": item.decision?.disposition ?? "pending", "owner_dispositions": ["accepted", "changes_requested", "needs_look"],
            "candidates": zip(candidates, files).map { ["id": $0, "slots": [$1.merging(["slot_id": "take"]) { $1 }]] },
            "target": ["id": target, "title": id, "revision": 1, "review_basis_signature": Data(target.utf8).ownerDigest, "candidate_ids": candidates,
                       "attachment_reference_ids": [String](), "manifest_id": "manifest"],
        ]
        if let decision = item.decision { detail["decision"] = ["disposition": decision.disposition] }
        if let suggestion = item.suggestion {
            detail["agent_suggestions"] = [["id": suggestion.id, "disposition": suggestion.disposition, "note": suggestion.note]]
            detail["suggestions"] = [["id": suggestion.id, "winner_id": suggestion.winner]]
        }
        return detail
    }
}
