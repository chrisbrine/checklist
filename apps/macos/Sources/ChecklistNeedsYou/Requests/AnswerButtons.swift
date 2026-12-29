import ChecklistOwner
import ChecklistTrustedControls
import SwiftUI

@MainActor
struct AnswerButtons {
    let session: AnswerSession
    let scene: AnswerScene
    let layout: AnswerLayout
    private var desk: RequestDesk { session.desk }
    private var gate: StripGuard { session.gate }
    private var form: OwnerRequest { scene.form }
    private var scale: CGFloat { layout.scale }
    private var opener: String { form.short == nil || scene.statement?.lines.isEmpty == false ? "Review…" : "Answer…" }

    var first: String {
        if session.offered != nil { return "offer" }
        if scene.state == AnswerScene.noRoom { return "Show them" }
        if scene.state != nil { return "status" }
        if scene.look != nil { return "look" }
        if layout.opener { return "open" }
        return scene.options.isEmpty ? "send" : "1"
    }

    var hint: String {
        if let status = scene.state { return status }
        if let look = scene.look { return "Look at \(form.evidence[look].name.quotedOption) first." }
        if layout.opener { return opener == "Review…" ? "Review shows all that you send." : "Answer opens \(scene.options.count) options." }
        if !scene.options.isEmpty { return "\(scene.options.count) options. None is chosen for you." }
        if scene.mode == .cancel { return "Cancel is open. Press Tab to reach it." }
        return scene.reason ?? scene.mode.button
    }

    func button(_ title: String, action: @escaping () -> Void) -> some View {
        HostButton(gate: gate, key: title, title: title, activate: action).label(title, scale: scale)
    }

    func begin(_ mode: AnswerMode) {
        session.mode = mode
        session.feedback = nil
        session.expanded = false
        session.reset()
        gate.neutral()
    }

    @ViewBuilder var primary: some View {
        if let title = session.offered, let action = session.offeredAction {
            HostButton(gate: gate, key: "offer", title: title, activate: action)
        } else if scene.state != nil {
            status
        } else if let index = scene.look {
            HostButton(gate: gate, key: "look", title: "Look at the file", style: (true, true)) { desk.look(at: [index]) }
                .label(hint, scale: scale)
            if form.short?.options.contains(where: { $0.id == "not_checked" }) == true {
                button("Not checked") { begin(.unchecked) }
            }
        } else if layout.opener {
            HostButton(gate: gate, key: "open", title: opener, style: (true, true)) {
                session.expanded = true
                session.reset()
                gate.neutral()
            }.label(hint, scale: scale)
        } else if scene.options.isEmpty && form.allowed.contains(scene.mode.verb) {
            send
        } else if form.short?.custom == true {
            button("Other answer…") { begin(.own) }
        }
    }

    @ViewBuilder private var status: some View {
        if scene.state == AnswerScene.noRoom {
            button("Show them") { session.showsPending = true }
        } else if let newer = desk.replacement {
            HostButton(gate: gate, key: "status", title: "Show the new version", style: (true, true)) {
                accept(newer)
            }
        } else if case let .pending(id) = desk.result {
            HostButton(gate: gate, key: "status", title: "Check receipt") { session.check(id, form: form) }
            if let retry = desk.retry, retry.version == desk.version {
                HostButton(gate: gate, key: "retry", title: "Retry original") { session.retry(id, retry) }
            }
        }
    }

    private func accept(_ newer: OwnerRequest) {
        Task {
            do { try await desk.accept(newer); begin(.answer) }
            catch { session.say(desk.problem ?? answerIssue(error)) }
        }
    }

    private var send: some View {
        let title = scene.mode.button
        let enabled = scene.plan != nil
        let effect = scene.statement?.effect ?? hint
        return HostButton(gate: gate, key: "send", title: title, style: (enabled && scene.mode != .cancel, enabled)) {
            if let plan = scene.plan { session.press(plan) }
        }.label("\(title) to \(scene.spoken). \(effect)", scale: scale)
    }

    @ViewBuilder var options: some View {
        if !scene.options.isEmpty {
            let starts = Array(stride(from: 0, to: scene.options.count, by: layout.columns))
            VStack(spacing: 6) {
                ForEach(starts, id: \.self) { start in optionRow(start) }
            }.accessibilityElement(children: .contain).accessibilityLabel(form.heading)
        }
    }

    private func optionRow(_ start: Int) -> some View {
        HStack(spacing: 6) {
            ForEach(start..<min(start + layout.columns, scene.options.count), id: \.self) { index in
                optionButton(index, scene.options[index])
            }
        }
    }

    private func optionButton(_ index: Int, _ option: RequestQuestion.Option) -> some View {
        let plan = session.plan(.answer, option: option)
        let reason = option.id == "not_checked" && plan == nil
        let enabled = plan.map(session.fits) ?? reason
        let label = layout.labels[index]
        let effect = option.id == "not_checked" ? "The request stays open." : "Closes the request."
        let spoken = "Answer \(label) to \(scene.spoken). \(effect) \(index + 1) of \(scene.options.count)."
        return HostButton(gate: gate, key: String(index + 1), title: label, style: (false, enabled)) {
            if reason { begin(.unchecked) }
            else if let plan { session.press(plan) }
        }.label(spoken, scale: scale, wrap: true)
            .frame(maxWidth: .infinity).frame(height: layout.row)
    }

    @ViewBuilder var snooze: some View {
        let verb: RequestResponse = form.allowed.contains(.unsnooze) ? .unsnooze : .snooze
        if let plan = session.plan(verb), session.fits(plan) {
            let title = verb == .unsnooze ? "Back to open" : "Snooze"
            HostButton(gate: gate, key: "snooze", title: title) { session.press(plan) }
                .label("\(title) · \(scene.spoken)", scale: scale)
        }
    }

    func goToMissing() {
        let guidance = form.guidance(draft: desk.draft, inspected: desk.inspected)
        if guidance.needsNotCheckedReason { session.showField(RequestDraft.note.rawValue) }
        else if let id = guidance.missingQuestionIDs.first ?? guidance.missingFileIDs.first {
            session.showField(id.rawValue)
        }
    }

    @ViewBuilder var commands: some View {
        ForEach(Array(form.commands.enumerated()), id: \.offset) { index, command in
            if let text = command["text"].string {
                Text(verbatim: text.stripText).font(.system(size: 13 * scale, design: .monospaced))
                commandButtons(index, command, text)
            }
        }
    }

    private func commandButtons(_ index: Int, _ command: WatchValue, _ text: String) -> some View {
        HStack {
            copy("Copy command", "command-\(index)", text)
            if let path = command["working_directory"].string {
                Text(verbatim: "In " + path.stripText)
                copy("Copy", "folder-\(index)", path)
            }
        }
    }

    private func copy(_ title: String, _ key: String, _ value: String) -> some View {
        HostButton(gate: gate, key: key, title: title) {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(value.stripText, forType: .string)
        }.label(title + " " + value.stripText, scale: scale)
    }
}
