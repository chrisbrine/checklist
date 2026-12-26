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
    let writer = NativeDraftSource()
    var expanded = false
    var note = false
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
            id == RequestDraft.note ? self.desk.draft.explanation : self.desk.draft.text[id] ?? ""
        }, set: { text in
            let receipt = self.desk.nativeEdit(id.rawValue, .string(text), from: self.writer.next(), seen: seen)
            if !receipt.accepted { self.say("That edit could not be kept. Check the form and text length.") }
        })
    }

    func plan(_ response: RequestResponse, option: RequestQuestion.Option? = nil) -> AnswerPlan? {
        guard let form = desk.request, desk.meter?.pending != 16 else { return nil }
        var draft = desk.draft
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
                    await self.complete(outcome, verb: plan.response)
                } catch { await self.failed(error) }
            }
        } catch { say("The request changed. Nothing was sent.") }
    }

    func retry(_ id: String, _ plan: AnswerPlan) {
        do {
            let permit = try desk.reserveRetry(id, plan)
            Task {
                do { await complete(try await desk.retryOriginal(id, plan, permit), verb: plan.response) }
                catch { await failed(error) }
            }
        } catch { say("Check the receipt again.") }
    }

    func check(_ id: String, form: OwnerRequest) {
        Task {
            do { await complete(try await desk.recover(id, for: form), verb: nil) }
            catch { await failed(error) }
        }
    }

    private func complete(_ outcome: RequestCommitOutcome?, verb: RequestResponse?) async {
        guard let outcome else { say("It is not certain that this answer arrived."); return }
        mode = .answer
        expanded = false
        say(verb == .partial ? "Part sent." : "Answered · " + (desk.request?.heading ?? "Request"))
        let advance = UserDefaults.standard.object(forKey: "checklist.nextAnswer") as? Bool ?? true
        didSend(outcome.leavesQueue && advance)
        if !outcome.leavesQueue { try? await desk.open() }
    }

    private func failed(_ error: any Error) async {
        if (error as? ClientError) == .journalFull { say("Check an uncertain answer first."); return }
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
    let options: [RequestQuestion.Option]
    let look: Int?
    let reason: String?
    let note: Bool
    let text: Bool
    let state: String?
    let offered: Bool
    let feedback: String?
    let requester: String

    init(_ session: AnswerSession, _ form: OwnerRequest) {
        let desk = session.desk
        let mode = session.mode
        self.mode = mode
        self.form = form
        version = desk.version
        generation = session.generation
        requester = (form.entry.requester ?? form.record.text("requester") ?? "the requester").stripText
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
        state = Self.status(desk) ?? (full ? "Check an uncertain answer first." : nil)
        let display = candidate.flatMap { try? AnswerStatement($0, for: form) }
        statement = display
        plan = display == nil ? nil : candidate
    }

    private static func status(_ desk: RequestDesk) -> String? {
        if desk.changed { return "The agent changed this request. Nothing was sent." }
        if desk.sending { return "Sending…" }
        if desk.result?.isPending == true { return "It is not certain that this answer arrived." }
        if !desk.fresh { return "Checking this request…" }
        if desk.meter?.pending == 16 { return "Check an uncertain answer first." }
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
        let context = [form.heading, form.subtitle, form.place, requester, form.entry.blocking ? "blocks work" : nil]
        return context.compactMap { $0 }.joined(separator: ", ")
    }
}

func answerIssue(_ error: any Error) -> String {
    switch error {
    case ClientError.ownerProofRefused: "Checklist could not verify this answer."
    case ClientError.outcomeUnknown: "It is not certain that this answer arrived."
    case ClientError.refused(412, _): "The request changed. Nothing was sent."
    case ClientError.refused: "Checklist could not accept this answer. Check the request and try again."
    case ClientError.journalFull: "Check an uncertain answer first."
    default: ownerIssue(error)
    }
}
