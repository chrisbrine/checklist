import ChecklistFileReferences
import ChecklistOwner
import ChecklistTrustedControls
import SwiftUI

enum AnswerMode {
    case answer, own, ask, cannot, unchecked, cancel, part

    var verb: RequestResponse {
        switch self {
        case .ask: .clarification
        case .cannot: .cannotDo
        case .cancel: .cancel
        case .part: .partial
        default: .answer
        }
    }

    var button: String {
        switch self {
        case .answer: "Send answer"
        case .own: "Send this answer"
        case .ask: "Send question"
        case .cannot: "Send: cannot do"
        case .unchecked: "Send: not checked"
        case .cancel: "Cancel this request"
        case .part: "Send part"
        }
    }

    func field(_ name: String) -> String? {
        switch self {
        case .ask: "Your question to \(name)"
        case .cannot: "Why you cannot do this"
        case .unchecked: "Why this was not checked"
        case .cancel: "Reason, if you like"
        default: nil
        }
    }
}

@MainActor @Observable
package final class AnswerSession {
    package let desk: RequestDesk
    package var didSend: (Bool) -> Void = { _ in }
    package var showField: (String) -> Void = { _ in }
    package var openProject: () -> Void = {}
    package var move: (Int) -> Void = { _ in }
    let gate: StripGuard
    package var isTyping: Bool { gate.isTyping }
    let writer = NativeDraftSource()
    var expanded = false
    var note = false
    var showsPending = false
    var mode = AnswerMode.answer {
        didSet { if mode != oldValue { feedback = nil; reset() } }
    }
    var feedback: String?
    var offered: String?
    var offeredAction: (() -> Void)?
    var generation = UUID()

    package convenience init(desk: RequestDesk) { self.init(desk: desk, gate: StripGuard()) }

    init(desk: RequestDesk, gate: StripGuard) {
        self.gate = gate
        self.desk = desk
        gate.scrolls = true
        gate.refused = { [weak self] in self?.say("Wait a moment, then press again.") }
    }

    /// Whether the strip has its row of buttons now. Without it an offer needs another place.
    package var takesOffers: Bool { !desk.unavailable && desk.request.map { !$0.allowed.isEmpty || desk.changed } == true }

    package func offer(_ title: String, action: @escaping () -> Void) {
        offered = title.stripText
        let view = desk.presentation
        offeredAction = { [weak self] in
            guard let self, desk.presentation == view else { return }
            offered = nil
            offeredAction = nil
            action()
        }
        reset()
        Task { @MainActor in self.gate.focus("offer") }
    }

    func reset() { generation = UUID(); gate.reset() }

    func say(_ message: String) {
        feedback = message
        AccessibilityNotification.Announcement(message).post()
        reset()
    }

    func back() {
        if expanded { expanded = false }
        else { mode = .answer; note = false }
        reset()
        gate.neutral()
    }

    func binding(_ id: OpaqueID) -> Binding<String> {
        let seen = desk.draft.history.fields[id]?.version ?? 0
        return Binding(get: {
            let draft = self.writer.displayed(self.desk.draft, form: self.desk.request)
            return id == RequestDraft.note ? draft.explanation : draft.text[id] ?? ""
        }, set: { text in
            let receipt = self.desk.nativeEdit(id.rawValue, .string(text), from: self.writer.next(), seen: seen)
            if !receipt.accepted { self.say("That edit could not be kept. Check the form and text length.") }
        })
    }

    func plan(_ response: RequestResponse, option: RequestQuestion.Option? = nil) -> AnswerPlan? {
        guard let form = desk.request, desk.meter?.pending != 16 else { return nil }
        var draft = desk.draft
        if mode == .own && response == .answer {
            guard let question = form.short, question.custom,
                  draft.text[question.id.opaqueID]?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false else { return nil }
            draft.selections[question.id.opaqueID] = nil
        }
        if let option, let question = form.short {
            draft.chooseOption(option.id.opaqueID, for: question.id.opaqueID, multiple: false, selected: false)
        }
        return try? desk.plan(response, with: draft)
    }

    func fits(_ plan: AnswerPlan) -> Bool {
        guard let meter = desk.meter, let form = desk.request, let feature = try? plan.feature(form.draftScope) else {
            return false
        }
        return meter.canAdmit(plan.action.intent, feature: feature)
    }

    func press(_ plan: AnswerPlan) {
        do {
            let permit = try desk.reserve(plan)
            reset()
            Task {
                do {
                    let outcome = try await desk.send(plan, permit: permit)
                    await self.complete(outcome, plan: plan)
                } catch { await self.failed(error) }
            }
        } catch { say("The request changed. Nothing was sent.") }
    }

    func retry(_ id: String, _ plan: AnswerPlan) {
        do {
            let permit = try desk.reserveRetry(id, plan)
            Task {
                do { await complete(try await desk.retryOriginal(id, plan, permit), plan: plan) }
                catch { await failed(error) }
            }
        } catch { say("Check the receipt again.") }
    }

    func check(_ id: String, form: OwnerRequest) {
        Task {
            do { await complete(try await desk.recover(id, for: form), plan: nil) }
            catch { await failed(error) }
        }
    }

    private func complete(_ outcome: RequestCommitOutcome?, plan: AnswerPlan?) async {
        guard let outcome else { say("It is not certain that this answer arrived."); return }
        mode = .answer
        expanded = false
        if let plan, plan.response == .partial, let form = desk.request {
            say("Part sent." + form.remaining(plan.draft))
        } else { say("Answered · " + (desk.request?.heading ?? "Request")) }
        let advance = UserDefaults.standard.object(forKey: "checklist.nextAnswer") as? Bool ?? true
        didSend(outcome.leavesQueue && advance)
        if !outcome.leavesQueue { try? await desk.open() }
    }

    private func failed(_ error: any Error) async {
        if (error as? ClientError) == .journalFull { say(AnswerScene.noRoom); return }
        say(answerIssue(error))
        try? await desk.open()
    }
}

@MainActor
struct AnswerScene {
    let form: OwnerRequest
    let mode: AnswerMode
    let version, generation: UUID
    let plan: AnswerPlan?
    let statement: AnswerStatement?
    var shownLines: [String] {
        guard let statement else { return [] }
        let reason = statement.arguments["explanation"].string?.stripText
        return !statement.lines.isEmpty && statement.lines.last == reason ? Array(statement.lines.dropLast()) : statement.lines
    }
    let options: [RequestQuestion.Option]
    let look: Int?
    let reason: String?
    let note: Bool
    let text: Bool
    let state: String?
    static let noRoom = "Check an uncertain answer first."
    let offered: Bool
    let feedback: String?
    let requester: String

    let place: String
    let measured: CGFloat?

    init(_ session: AnswerSession, _ form: OwnerRequest, project: String? = nil, measured: CGFloat? = nil) {
        self.measured = measured
        let desk = session.desk
        let mode = session.mode
        self.mode = mode
        self.form = form
        version = desk.version
        generation = session.generation
        requester = form.requester
        place = form.location(project: project, duplicate: desk.ambiguous(form))
        let guidance = form.guidance(draft: desk.draft, inspected: desk.inspected)
        let waiting = form.evidence.firstIndex { !desk.inspected.contains($0) }
        let mustLook = mode == .answer && !guidance.hasNotChecked
        look = mustLook ? waiting : nil
        offered = session.offered != nil
        feedback = session.feedback
        reason = mode == .answer ? guidance.missingAnswerParts.first : nil
        let question = form.short
        text = mode == .own || (mode == .answer && question?.type == "text")
        options = mode == .answer && question?.type != "text" ? question?.options ?? [] : []
        note = session.note || !desk.draft.explanation.isEmpty
        let choice = mode == .unchecked ? question?.options.first { $0.id == "not_checked" } : nil
        let candidate = session.plan(mode.verb, option: choice)
        let full = candidate.map { !session.fits($0) } ?? false
        state = Self.status(desk, session.feedback) ?? (full ? Self.noRoom : nil)
        let display = candidate.flatMap { try? AnswerStatement($0, for: form) }
        statement = display
        plan = display == nil ? nil : candidate
    }

    private static func status(_ desk: RequestDesk, _ feedback: String?) -> String? {
        if desk.unavailable { return "This request is no longer available." }
        if desk.changed { return "The agent changed this request. Nothing was sent." }
        if desk.sending { return "Sending…" }
        if desk.result?.isPending == true { return "It is not certain that this answer arrived." }
        if !desk.fresh { return "Checking this request…" }
        if desk.meter?.pending == 16 || feedback == noRoom { return noRoom }
        if desk.projection.conflict { return "Choose one of two texts first." }
        if desk.draft.history.unresolved { return "Choose which files to keep first." }
        return nil
    }

    func destination(opener: Bool) -> String {
        guard !offered, state == nil, !opener, look == nil, options.isEmpty,
              mode != .cancel, mode != .part, plan != nil else { return "title" }
        return "send"
    }

    var spoken: String {
        let context = [form.heading, form.subtitle, place, requester, form.entry.blocking ? "blocks work" : nil]
        return context.compactMap { $0 }.joined(separator: ", ")
    }
}

func answerIssue(_ error: any Error) -> String {
    switch error {
    case let refError as FileReferenceError: refError.userMessage
    case ClientError.ownerProofRefused: "Checklist could not verify this answer."
    case ClientError.outcomeUnknown: "It is not certain that this answer arrived."
    case ClientError.refused(412, _): "The request changed. Nothing was sent."
    case ClientError.refused: "Checklist could not accept this answer. Check the request and try again."
    case ClientError.journalFull: "Check an uncertain answer first."
    default: ownerIssue(error)
    }
}
