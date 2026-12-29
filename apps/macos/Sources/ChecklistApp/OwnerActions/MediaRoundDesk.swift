import ChecklistStyle
import ChecklistTransport
import Foundation

package typealias MediaDecisionDraftRead = @MainActor @Sendable (ChecklistClient, WatchID) async throws -> [OpaqueID: WatchValue]

/// The one owner of what a round's views share: the unsent notes, the reads after a change and the decisions.
/// Cards, Closer look, the group decisions and other windows use the same desk. It lives while one of them does.
@MainActor package final class MediaRoundDesk {
    private struct Key: Hashable { let client: ObjectIdentifier; let round: WatchID }
    private struct Place { weak var client: ChecklistClient?; weak var desk: MediaRoundDesk? }
    private static var places: [Key: Place] = [:], unsaved: [ObjectIdentifier: MediaRoundDesk] = [:]
    private static var pendingObserver: NSObjectProtocol?, closeObserver: NSObjectProtocol?

    private let port: any MediaDeskPort
    private let clientID: ObjectIdentifier?
    private let saver: CoalescedSaver
    private var states: [OpaqueID: MediaCardState] = [:], installation: InstallationScope?
    /// What this Mac keeps for the owner, by item. Every write also goes here at once.
    private var saved: [OpaqueID: WatchValue]?, loading: Task<[OpaqueID: WatchValue], any Error>?
    private var dirtySaves: [OpaqueID: MediaCardState] = [:], closed = false
    /// Counts the changes. Cards that read after the same change share one read of the round.
    private var change = 0, header: (change: Int, read: Task<WatchValue, any Error>)?

    init(_ port: any MediaDeskPort, clientID: ObjectIdentifier? = nil, saveDebounce: Duration = .zero) {
        self.port = port; self.clientID = clientID; saver = CoalescedSaver(delay: saveDebounce)
    }

    package static func of(_ client: ChecklistClient, _ round: WatchID) -> MediaRoundDesk {
        installObservers()
        places = places.filter { $0.value.desk != nil && $0.value.client != nil }
        let key = Key(client: ObjectIdentifier(client), round: round)
        if let holder = places[key], holder.client === client, let desk = holder.desk { return desk }
        let desk = MediaRoundDesk(MediaClientPort(client, round), clientID: ObjectIdentifier(client), saveDebounce: .milliseconds(250))
        places[key] = Place(client: client, desk: desk)
        return desk
    }

    private static func installObservers() {
        if pendingObserver == nil { pendingObserver = MediaDecisionIssue.observePending { changed, added in if !added { syncEnded(for: changed) } } }
        if closeObserver == nil {
            closeObserver = NotificationCenter.default.addObserver(forName: ChecklistClient.didClose, object: nil, queue: nil) { notice in
                guard let closedClient = notice.object as? ChecklistClient else { return }
                Task { @MainActor in closeClient(closedClient) }
            }
        }
    }

    package static func closeClient(_ client: ChecklistClient) {
        let id = ObjectIdentifier(client)
        for (key, desk) in Array(unsaved) where desk.clientID == id { desk.releaseOnClose(); unsaved[key] = nil }
        for (key, holder) in Array(places) where key.client == id || holder.desk == nil || holder.client == nil {
            if key.client == id { holder.desk?.releaseOnClose() }; places[key] = nil
        }
    }

    package static var unsavedDeskCount: Int { unsaved.count }

    private func releaseOnClose() { closed = true; saver.cancel(); dirtySaves.removeAll(); Self.unsaved[ObjectIdentifier(self)] = nil }

    private static func syncEnded(for changedClient: ChecklistClient) {
        for holder in places.values where holder.client === changedClient { holder.desk?.syncPendingEnded() }
    }

    package func state(_ entry: InboxEntry) -> MediaCardState {
        if let state = states[entry.id.id.opaqueID] { state.entry = entry; return state }
        let state = MediaCardState(entry); states[state.id] = state; return state
    }

    // MARK: Views
    package func open(_ state: MediaCardState, isCard: Bool, strip: Bool = false) {
        if strip { state.strips += 1 }
        state.viewers += 1; if isCard { state.cards += 1 }
        if case .settled = state.decision { state.decision = .none }
        if isCard { need(state) } // A form reads by itself, because it checks the entry that the owner opened.
    }
    /// A decision that is being sent goes on without its view. `didSend` still tells the lists around it.
    package func close(_ state: MediaCardState, isCard: Bool, strip: Bool = false, didSend: @escaping () -> Void = {}) {
        if strip { state.strips -= 1 }
        state.viewers -= 1; if isCard { state.cards -= 1 }
        if state.viewers == 0, dirtySaves[state.id] != nil { saver.schedule(immediate: true) { await self.drainSaves() } }
        if state.isSending { state.left.append(didSend) }
    }

    // MARK: Reads
    /// Something of the round changed. Each shown item reads now, and another one when it is shown again.
    @discardableResult package func follow() -> MediaRoundDesk {
        change += 1
        for state in states.values {
            state.isBehind = true; read(state)
            if state.viewers > 0, state.review == nil, state.issue == nil { state.chances += 1 }
            if state.unsaved != nil { save(state, immediate: true) }
        }
        return self
    }
    package func need(_ state: MediaCardState) { state.isBehind = true; read(state) }

    /// One read of an item at a time. A change during a read makes it read once more.
    private func read(_ state: MediaCardState) {
        guard !state.isReading, follows(state) else { return }
        state.isReading = true
        Task {
            while state.isBehind, follows(state) {
                state.isBehind = false
                do { try await refresh(state) } catch { state.outdated = ownerIssue(error) }
            }
            state.isReading = false
        }
    }
    /// A form of a round in preparation has its own steps, so only its own buttons read it again.
    private func follows(_ state: MediaCardState) -> Bool { state.cards > 0 || state.viewers > 0 && state.review?.state == "open" }
    /// The notes, and a decision that this Mac sent earlier. Returns whether the caller should skip loading the item.
    package func recover(_ state: MediaCardState) async throws -> Bool {
        try await loadNotes(); state.restore(saved?[state.id]); await reconcile(state)
        return state.decision.isReceipt && state.cards == 0 || state.review == nil && state.issue == ownerIssue(MediaDecisionIssue.roundDeleted)
    }
    package func refresh(_ state: MediaCardState) async throws { if try await !recover(state) { try await load(state) } }
    /// Reads one item. `listed` refuses another target than the one of the entry.
    func load(_ state: MediaCardState, listed: Bool = false) async throws {
        state.reads.begun += 1
        let entry = state.entry, read = state.reads.begun
        async let round = roundHeader(); async let item = port.item(entry.id.id)
        do { try await show(.of(entry, round: round, item: item, checkListedTarget: listed), in: state, read: read) }
        catch ClientError.refused(404, "NOT_FOUND") where state.issue == ownerIssue(MediaDecisionIssue.receiptExpired) { state.clearDeleted() }
    }
    /// The notes come first, so that no box is open before the owner's saved text stands in it.
    func show(_ review: MediaReview, in state: MediaCardState, read: Int = .max) async throws {
        try await loadNotes(); state.restore(saved?[state.id])
        guard read > state.reads.shown else { return }
        if read != .max { state.reads.shown = read }; state.show(review)
    }
    private func roundHeader() async throws -> WatchValue {
        if let header, header.change == change { return try await header.read.value }
        let read = Task { try await port.header() }, mine = change; header = (mine, read)
        defer { if header?.change == mine { header = nil } }
        return try await read.value
    }

    // MARK: Notes
    private func loadNotes() async throws {
        let current = try await port.scope()
        if current != installation { (installation, saved, loading) = (current, nil, nil); states.values.forEach { $0.forget() } }
        guard saved == nil else { return }
        let load = loading ?? Task { try await port.notes() }; loading = load; defer { loading = nil }
        let rows = try await load.value
        guard installation == current else { throw ClientError.stale }
        if saved == nil { saved = rows }
    }

    /// The owner's unsent notes and picks, by item.
    package static func notes(_ client: ChecklistClient, _ round: WatchID) async throws -> [OpaqueID: WatchValue] {
        let desk = of(client, round); try await desk.loadNotes(); await desk.flushSaves(); return desk.saved ?? [:]
    }

    /// The items whose last decision is being sent, has no final reply or has a receipt that nobody settled.
    package static func openItems(_ client: ChecklistClient, _ round: WatchID) async throws -> Set<OpaqueID> {
        let kept = try await MediaDecisionHistory.entries(using: client).filter { entry in
            entry.id.project.opaqueID == round.project.opaqueID && entry.record["round_id"].string.opaqueID == round.id.opaqueID
        }
        let sending = of(client, round).states.values.filter(\.isSending).map(\.id)
        return Set(kept.map(\.id.id.opaqueID) + sending)
    }

    func type(_ text: String, in state: MediaCardState) { if state.type(text) { save(state) } }
    package func typeOwn(_ text: String, in state: MediaCardState, replacingAdvice: Bool = false) { if state.typeOwn(text, replacingAdvice: replacingAdvice) { save(state) } }
    func choose(_ candidate: String, in state: MediaCardState) { if state.choose(candidate) { save(state) } }
    package func chooseOwn(_ candidate: String, in state: MediaCardState, replacingAdvice: Bool = false) { if state.chooseOwn(candidate, replacingAdvice: replacingAdvice) { save(state) } }

    /// Coalesces rapid keystrokes into a serialized debounced writer, changing only each dirty item in the latest record.
    private func save(_ state: MediaCardState, immediate: Bool = false) {
        guard !closed else { return }
        saved?[state.id] = state.row
        dirtySaves[state.id] = state
        saver.schedule(immediate: immediate) { await self.drainSaves() }
    }

    private func drainSaves() async {
        while !closed, !dirtySaves.isEmpty {
            let batch = dirtySaves; dirtySaves = [:]
            let owner = installation
            for (id, state) in batch where !closed { await saveOne(state, id: id, owner: owner) }
            Self.unsaved[ObjectIdentifier(self)] = (!closed && states.values.contains { $0.unsaved != nil }) ? self : nil
        }
    }

    private func saveOne(_ state: MediaCardState, id: OpaqueID, owner: InstallationScope?) async {
        do {
            guard try await port.scope() == owner else { throw ClientError.stale }
            try await port.save(state.row, for: id)
            if dirtySaves[id] == nil { state.unsaved = nil }
        } catch {
            if !closed, dirtySaves[id] == nil { state.unsaved = ownerIssue(error) }
        }
    }

    package func flushSaves() async { await saver.flush { await self.drainSaves() } }

    // MARK: Decisions
    /// `review` is the one that the pressed view shows. When the item has changed since, the check before the signature refuses.
    package func decide(_ choice: MediaDecisionConfirmation, on review: MediaReview, _ inspected: Set<MediaOriginal>, in state: MediaCardState) async {
        guard !state.isBusy, !state.decision.isUnknown else { return }
        await send(choice, review, inspected, retry: nil, in: state)
    }
    /// Sends an open decision once more, under its own command.
    package func retry(on review: MediaReview, _ inspected: Set<MediaOriginal>, in state: MediaCardState) async {
        guard !state.isBusy, case .unknown(let sent) = state.decision, let choice = sent.choice else { return }
        await send(choice, review, inspected, retry: sent, in: state)
    }
    /// The owner has seen the receipt. One that is already gone counts as settled.
    package func settle(_ state: MediaCardState) async {
        guard case .receipt(let result) = state.decision else { return }
        do { try await take(result, state); state.decision = .settled(result) }
        catch { state.issue = ownerIssue(error) }
    }
    package func clear(_ flag: MediaSuggestion, in state: MediaCardState) {
        guard !state.isBusy, let review = state.review else { return }
        (state.isClearing, state.issue) = (true, nil)
        Task {
            do { try await port.clear(flag, review); state.changes += 1; change += 1 }
            catch { state.issue = ownerIssue(error) }
            state.isClearing = false; need(state)
        }
    }
}

private extension MediaRoundDesk {
    func send(_ choice: MediaDecisionConfirmation, _ review: MediaReview, _ inspected: Set<MediaOriginal>, retry: MediaSentDecision?, in state: MediaCardState) async {
        state.isSending = true; await sendReserved(choice, review, inspected, retry: retry, in: state)
    }
}

extension MediaRoundDesk {
    package func sendReserved(_ choice: MediaDecisionConfirmation, _ review: MediaReview, _ inspected: Set<MediaOriginal>, retry: MediaSentDecision?, in state: MediaCardState) async {
        state.issue = nil
        defer { state.isSending = false; state.left.forEach { $0() }; state.left = [] }
        let shown = review.inspection.flatMap { Set($0.evidence).isSubset(of: inspected) ? $0 : nil }
        do {
            try await state.steps.take {
                if let retry, state.decision != .unknown(retry) { return }
                if retry == nil, try await isHeldUp(state) { return }
                await arrived(try await port.send(choice, review, inspected: shown, retry: retry?.id), choice, in: state, direct: true)
            }
        } catch { await retryFailed(error, retry: retry, in: state) }
    }
}

private extension MediaRoundDesk {
    func retryFailed(_ error: any Error, retry: MediaSentDecision?, in state: MediaCardState) async {
        if let sent = retry {
            if await isGone(state) { return endLost(resolveLost(error, for: sent, in: state), changed: true, in: state) }
            if MediaDecisionIssue.shouldCheckReceipt(after: error) { try? await state.steps.take { await finishRetry(sent, fallback: error, in: state) }; return }
        }
        state.issue = error is CancellationError ? "The round changed at that moment, so nothing was sent. Press again." : ownerIssue(error)
    }
    func finishRetry(_ sent: MediaSentDecision, fallback: any Error, in state: MediaCardState) async {
        guard let result = await outcome(of: sent, state) else { return endLost(nil, changed: false, in: state) }
        if !result.isPending { state.issue = nil; return await arrived(result, sent.choice, in: state) }
        state.issue = ownerIssue(fallback)
    }
    func endLost(_ error: (any Error)?, changed: Bool, in state: MediaCardState) {
        if (error as? MediaDecisionIssue) == .roundDeleted { state.clearDeleted() }
        (state.decision, state.changes) = (.none, state.changes + (changed ? 1 : 0))
        if state.issue != ownerIssue(MediaDecisionIssue.roundDeleted) { need(state) }
    }
    /// An earlier decision without a final reply holds up the next one. One that is recorded does not: its receipt goes.
    func isHeldUp(_ state: MediaCardState) async throws -> Bool {
        guard let earlier = try await port.sent(state.entry) else { return false }
        let result = await outcome(of: earlier, state)
        if result?.isPending == true { state.decision = .unknown(earlier) }
        else if let result { try await take(result, state) }
        else if state.issue == ownerIssue(MediaDecisionIssue.roundDeleted) || state.issue == ownerIssue(MediaDecisionIssue.receiptExpired) { return true }
        state.issue = nil; return result?.isPending == true
    }
    /// The reply of a sent decision. Without one it stays pending. A refusal or proof leaves the journal, and then there is none.
    func outcome(of sent: MediaSentDecision, _ state: MediaCardState) async -> OwnerResult? {
        do { return try await port.receipt(sent, state.entry) } catch {
            guard await isGone(state) else { return .pending(sent.id) }
            if resolveLost(error, for: sent, in: state) == .roundDeleted { state.clearDeleted() }
            state.changes += 1; return nil
        }
    }
    func resolveLost(_ error: any Error, for sent: MediaSentDecision, in state: MediaCardState) -> MediaDecisionIssue? {
        let ended = (error as? MediaDecisionIssue) ?? MediaDecisionIssue.ended(for: sent.id)
        if let ended { state.issue = ownerIssue(ended); return ended }
        if case ClientError.invalidRequest = error { return nil }
        state.issue = ownerIssue(error); return nil
    }
    func isGone(_ state: MediaCardState) async -> Bool { do { return try await port.sent(state.entry) == nil } catch { return false } }
    func syncPendingEnded() {
        for state in states.values where !state.isSending {
            guard case .unknown(let sent) = state.decision else { continue }
            if let issue = MediaDecisionIssue.ended(for: sent.id) { state.issue = ownerIssue(issue); endLost(issue, changed: true, in: state) }
            else if state.viewers > 0 { Task { await reconcile(state) } }
        }
    }
    /// Looks for a decision that this Mac sent and has not settled, also one of an earlier visit.
    func reconcile(_ state: MediaCardState) async {
        guard !state.isSending else { return }
        try? await state.steps.take {
            if case .receipt = state.decision { return await state.autoSettle ? settle(state) : () }
            guard let sent = try await port.sent(state.entry) else { return finishMissing(state) }
            guard let result = await outcome(of: sent, state) else { return state.decision = .none }
            await arrived(result, sent.choice, in: state)
        }
    }
    func finishMissing(_ state: MediaCardState) {
        guard case .unknown(let sent) = state.decision else { return }
        if let issue = MediaDecisionIssue.ended(for: sent.id) { state.issue = ownerIssue(issue); if issue == .roundDeleted { state.clearDeleted() } }
        (state.decision, state.changes) = (.none, state.changes + 1)
    }
    func arrived(_ result: OwnerResult, _ choice: MediaDecisionConfirmation?, in state: MediaCardState, direct: Bool = false) async {
        guard case .committed = result else { return state.decision = .unknown(.init(id: result.id, choice: choice)) }
        let isNew = state.isSending || state.decision.isUnknown
        if state.sent(choice) { save(state, immediate: true) }
        state.decision = .receipt(result); change += 1
        if state.autoSettle || direct && state.cards > 0 { await settle(state) }
        if isNew, state.decision.isReceipt { state.changes += 1 }
        need(state)
    }
    /// Takes a receipt out of the journal. The list of answers shows the journal, so it reads again.
    func take(_ result: OwnerResult, _ state: MediaCardState) async throws { try await port.settle(result, state.entry); state.changes += 1 }
}
