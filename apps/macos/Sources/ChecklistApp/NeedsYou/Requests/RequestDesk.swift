import ChecklistFileReferences
import ChecklistOwner
import ChecklistStyle
import Foundation
import Observation

/// A review and its request have the same key. A page, an alert and a native view
/// can each open a different representation without creating another writer.
@MainActor @Observable
package final class RequestDesk {
    private struct Key: Hashable {
        let client: ObjectIdentifier
        let project, request: OpaqueID
    }
    private struct Place { weak var desk: RequestDesk? }
    private static var places: [Key: Place] = [:]
    static var dirty: [ObjectIdentifier: RequestDesk] = [:]

    private static let storeWatch = NotificationCenter.default.addObserver(
        forName: DraftCapacity.changed, object: nil, queue: nil
    ) { notice in
        guard let meter = notice.object as? DraftCapacity else { return }
        Task { @MainActor in
            for desk in dirty.values where desk.meter === meter && desk.state == .unsaved {
                desk.retryWhenPossible()
            }
        }
    }

    private static let closeWatch = NotificationCenter.default.addObserver(
        forName: ChecklistClient.didClose, object: nil, queue: nil
    ) { notice in
        guard let closedClient = notice.object as? ChecklistClient else { return }
        Task { @MainActor in closeClient(closedClient) }
    }

    package static func closeClient(_ client: ChecklistClient) {
        let id = ObjectIdentifier(client)
        for desk in Array(dirty.values) where desk.client === client { desk.revoke() }
        for (key, place) in Array(places) where key.client == id || place.desk == nil {
            if key.client == id { place.desk?.revoke() }
            places[key] = nil
        }
    }

    package static func of(_ client: ChecklistClient, _ target: RequestTarget) -> RequestDesk {
        _ = storeWatch
        _ = closeWatch
        places = places.filter { $0.value.desk != nil }
        let key = Key(client: ObjectIdentifier(client), project: target.project, request: target.request)
        if let desk = places[key]?.desk { return desk }
        let desk = RequestDesk(client, target)
        places[key] = Place(desk: desk)
        return desk
    }

    let client: ChecklistClient
    package let target: RequestTarget
    package private(set) var presentation = UUID().uuidString
    private(set) var request: OwnerRequest?
    private(set) var installation: InstallationScope?
    private(set) var replacement: OwnerRequest?
    private(set) var state = DraftState.saved
    private(set) var problem: String?
    private var reason: String?
    var draft = RequestDraft()
    var inspected = Set<EvidenceTarget>()
    var viewing: EvidenceVisit?
    struct EarlierFileChoice {
        let note: FileNote
        let choice: FileChoiceResult
        let signer: (any FileProofSigning)?
    }
    var earlierPanels: [UUID: EarlierFileChoice] = [:]
    private(set) var unavailable = false
    private(set) var fresh = false
    @ObservationIgnored private var installID = UUID()
    var retry: AnswerPlan?
    var result: OwnerResult?
    var sending = false
    var version = UUID()
    var permission: AnswerPermission?
    @ObservationIgnored var sequences: [UUID: Int] = [:]
    @ObservationIgnored var panels: [UUID: OwnerRequest] = [:]
    @ObservationIgnored var attempts: [OpaqueID: AnswerFileUpload] = [:]
    @ObservationIgnored private let saver = CoalescedSaver(delay: .milliseconds(150))
    @ObservationIgnored private var readID = UUID()
    @ObservationIgnored var meter: DraftCapacity?
    var saveDebounce: Duration { get { saver.delay } set { saver.delay = newValue } }

    private init(_ client: ChecklistClient, _ target: RequestTarget) {
        (self.client, self.target) = (client, target)
    }

    package var projection: DraftProjection {
        guard let request, !unavailable else { return DraftProjection(fields: [:], state: state) }
        let ids = request.questions.map(\.id.opaqueID) + request.fileQuestions.map(\.id.opaqueID) + [RequestDraft.note]
        var fields: [OpaqueID: DraftField] = [:]
        for id in ids { fields[id] = draft.field(id, state: state) }
        return DraftProjection(fields: fields, state: state, reason: reason)
    }

    package var review: OpaqueID? { request?.record["review_request_id"].string.opaqueID }
    package var revision: Int64? { request?.record["revision"].integer }
    package var formRevision: Int64? { request?.record["form_revision"].integer }
    package var changed: Bool { replacement != nil }

    package func open() async throws {
        let id = UUID()
        readID = id
        let scope = try await client.currentScope()
        let latest: OwnerRequest
        do { latest = try await target.read(client) }
        catch {
            if id == readID { readFailed(error) }
            throw error
        }
        guard id == readID else { throw CancellationError() }
        try await install(latest, for: scope)
    }

    func readFailed(_ error: any Error) {
        if (error as? ClientError)?.isUnavailableProjection == true {
            invalidate()
            unavailable = true
            replacement = nil
        } else if WatchIssue(error) == .denied || (error as? ClientError) == .revoked { revoke() }
        else { invalidate() }
    }

    func install(_ latest: OwnerRequest, for scope: InstallationScope) async throws {
        guard installation == nil || installation == scope else { revoke(); throw ClientError.revoked }
        if let request, latest.draftScope != request.draftScope {
            unavailable = false
            replacement = latest
            invalidate()
            return
        }
        let reading = UUID()
        installID = reading
        let snapshot = try await client.draftSnapshot(latest.draftScope, in: scope)
        guard reading == installID else { throw CancellationError() }
        guard installation == nil || installation == scope else { throw ClientError.stale }
        let first = request == nil
        if first {
            draft = try snapshot.data.map { try JSONDecoder().decode(RequestDraft.self, from: $0) } ?? RequestDraft()
            installation = scope
            meter = snapshot.capacity
        }
        if differs(latest) { invalidate() }
        request = latest
        unavailable = false
        replacement = nil
        fresh = true
        if first { try await restoreCommands(latest) }
    }

    func ambiguous(_ form: OwnerRequest) -> Bool {
        Self.places.values.contains { place in
            guard let other = place.desk, other !== self, other.client === client,
                  let previous = other.request else { return false }
            return previous.title == form.title && previous.heading == form.heading &&
                previous.place == form.place && previous.requester == form.requester
        }
    }

    /// The page shows this version already, as after another alert about the open request. The strip then comes along without its
    /// button "Show the new version". A version that the page does not show stays waiting.
    package func showNewVersion(revision: Int64, form: Int64) async throws {
        guard let replacement, replacement.record["revision"].integer == revision,
              replacement.record["form_revision"].integer == form else { return }
        try await accept(replacement)
    }

    private func differs(_ latest: OwnerRequest) -> Bool {
        request?.fence != latest.fence || request?.record != latest.record || request?.review != latest.review
    }

    func accept(_ latest: OwnerRequest) async throws {
        guard let request, let installation, latest.fence == replacement?.fence else { throw WatchIssue.changed }
        try await flush()
        let snapshot = try await client.draftSnapshot(latest.draftScope, in: installation)
        let prior = draft
        var next = try snapshot.data.map { try JSONDecoder().decode(RequestDraft.self, from: $0) }
            ?? prior.reconciled(from: request, to: latest)
        for file in latest.fileQuestions.map(\.id.opaqueID) {
            let carried = ((prior.files[file] ?? []) + (prior.history.beside[file] ?? [])).filter(\.isCopy)
            next.history.beside[file, default: []].append(contentsOf: carried)
            if next.history.beside[file]?.isEmpty == true { next.history.beside[file] = nil }
        }
        next.history.priorChoices = prior.choices(in: request)
        self.request = latest
        replacement = nil
        result = nil
        draft = next
        meter = snapshot.capacity
        attempts = [:]
        invalidate()
        fresh = true
        edited()
    }

    package func invalidate() {
        fresh = false
        installID = UUID()
        viewing = nil
        permission?.revoke()
        retry = nil
        presentation = UUID().uuidString
        inspected = []
        version = UUID()
    }

    package func revoke() {
        saver.reset()
        invalidate()
        readID = UUID(); request = nil; unavailable = false
        earlierPanels = [:]; attempts = [:]; panels = [:]
        replacement = nil; result = nil; installation = nil
        state = .saved; problem = nil; reason = nil; draft = RequestDraft()
        Self.dirty[ObjectIdentifier(self)] = nil
    }

    func edited() {
        guard let request else { return }
        permission?.revoke()
        retry = nil
        version = UUID()
        draft.history.edited = Date()
        draft.history.request = target.request
        draft.history.name = request.title
        draft.history.project = request.entry.projectName
        Self.dirty[ObjectIdentifier(self)] = self
        guard let data = try? encoded(), meter?.fits(data, at: request.draftScope) == true else {
            if draft.isEmpty { queueWrite(); return }
            failed(full: true)
            return
        }
        queueWrite()
    }

    private func encoded() throws -> Data? {
        draft.isEmpty ? nil : try JSONEncoder().encode(draft)
    }

    private func retryWhenPossible() {
        guard let request, let data = try? encoded(), meter?.fits(data, at: request.draftScope) == true else { return }
        queueWrite()
    }

    private func queueWrite(immediate: Bool = false) {
        state = .held
        saver.schedule(immediate: immediate) { await self.writeLatest() }
    }

    private func writeLatest() async {
        while state == .held, let request, let installation {
            let writingVersion = version
            do {
                try await client.storeDraft(encoded(), at: request.draftScope, in: installation)
                guard version == writingVersion else { continue }
                (state, problem, reason) = (.saved, nil, nil)
                Self.dirty[ObjectIdentifier(self)] = nil
            } catch {
                guard version == writingVersion else { continue }
                failed(full: (error as? ClientError) == .journalFull)
            }
        }
    }

    private func failed(full: Bool) {
        state = .unsaved
        reason = full ? "full" : "disk"
        problem = full ? "Not saved. The store for drafts on this Mac is full. If Checklist stops, this text is lost."
            : "Not saved. The disk refused it. If Checklist stops, this text is lost."
    }

    package func flush() async throws {
        if state == .unsaved { state = .held }
        if state == .held { saver.schedule(immediate: true) { await self.writeLatest() } }
        await saver.flush { await self.writeLatest() }
        guard state == .saved else { throw ClientError.journalFull }
    }
}
