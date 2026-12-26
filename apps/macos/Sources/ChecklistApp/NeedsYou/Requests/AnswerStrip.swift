import ChecklistOwner
import ChecklistTrustedControls
import SwiftUI
import ChecklistStyle

package struct AnswerStrip: View {
    let session: AnswerSession
    @Environment(\.checklistTextScale) private var scale
    @State private var size = CGSize(width: 900, height: 598)
    package init(session: AnswerSession) { self.session = session }

    package var body: some View {
        let desk = session.desk
        if let form = desk.request, !form.allowed.isEmpty || desk.changed {
            let scene = AnswerScene(session, form)
            let layout = AnswerLayout(scene, size: size, scale: min(1.8, max(1, scale)),
                                      open: session.expanded, draft: desk.draft)
            AnswerBar(session: session, scene: scene, layout: layout)
                .background(StripBounds(size: $size))
                .sheet(item: Binding(get: { desk.viewing }, set: { desk.viewing = $0 })) {
                    InspectionViewer(visit: $0, desk: desk)
                }
        }
    }
}

private struct AnswerBar: View {
    let session: AnswerSession
    let scene: AnswerScene
    let layout: AnswerLayout
    @State private var verify = false
    @State private var scrolled = false
    @FocusState private var field: OpaqueID?
    @AppStorage("checklist.answerKeys") private var keys = true
    @AppStorage("checklist.nextAnswer") private var next = true
    private var desk: RequestDesk { session.desk }
    private var gate: StripGuard { session.gate }
    private var form: OwnerRequest { scene.form }
    private var scale: CGFloat { layout.scale }
    private var actions: AnswerButtons { .init(session: session, scene: scene, layout: layout) }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            place
            ScrollViewReader { proxy in
                scrolling
                footer(proxy)
            }
        }
        .font(.system(size: 13 * scale))
        .padding(.horizontal, 14).padding(.vertical, 8)
        .frame(maxWidth: .infinity).frame(height: layout.height)
        .background(Color(nsColor: .windowBackgroundColor))
        .background(StripSurface(gate: gate))
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Answer to \(scene.spoken)")
        .onAppear { configure() }
        .onChange(of: signature) { configure() }
        .onDisappear { gate.current = { false }; gate.handleKey = { _ in false }; desk.permission?.revoke() }
    }

    private var scrolling: some View {
        ScrollView {
            content.frame(maxWidth: .infinity, alignment: .leading)
                .background(GeometryReader { box in
                    Color.clear.onChange(of: box.frame(in: .named("strip")).minY) { _, value in
                        gate.reset()
                        scrolled = value < -8
                    }
                })
        }.coordinateSpace(name: "strip")
    }

    private var signature: String {
        [scene.version.uuidString, scene.generation.uuidString, String(describing: layout),
         scene.state ?? "", scene.mode.button, scene.note.description, session.feedback ?? "",
         desk.state.rawValue, keys.description].joined(separator: "|")
    }

    private func configure() {
        gate.reset()
        let version = scene.version, generation = scene.generation
        gate.current = { [weak session] in
            guard let session else { return false }
            return session.desk.version == version && session.generation == generation && !session.desk.sending
        }
        gate.handleKey = handle
    }

    private func closes(_ event: NSEvent, _ flags: NSEvent.ModifierFlags) -> Bool {
        event.keyCode == 53 || (flags == .command && event.charactersIgnoringModifiers == "[")
    }

    private func handle(_ event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])
        if flags == .command, [36, 76].contains(event.keyCode) {
            gate.focus(scene.destination(opener: layout.opener))
            return true
        }
        if closes(event, flags) {
            guard session.expanded || scene.mode != .answer else { return false }
            session.back()
            return true
        }
        guard flags.isEmpty, let focused = gate.focusedKey else { return false }
        if event.keyCode == 48 && focused == "title" { gate.focus(actions.first); return true }
        guard keys, !event.isARepeat else { return false }
        return shortcut(event, focused)
    }

    private func shortcut(_ event: NSEvent, _ focused: String) -> Bool {
        if [125, 126].contains(event.keyCode) && focused == "title" {
            session.move(event.keyCode == 125 ? 1 : -1)
            return true
        }
        let value = event.charactersIgnoringModifiers?.lowercased() ?? ""
        if value == "n" { showNote(); return true }
        var choice = Int(value)
        if let index = Int(focused), [123, 124].contains(event.keyCode) {
            choice = index + (event.keyCode == 123 ? -1 : 1)
        }
        guard let choice, (1...8).contains(choice), choice <= scene.options.count else { return false }
        if layout.opener { session.expanded = true; session.reset() }
        Task { @MainActor in gate.focus(String(choice)) }
        return true
    }

    private var place: some View {
        HStack {
            HostButton(gate: gate, key: "title", title: scrolled ? form.heading : form.place, help: scene.spoken)
                .label(scene.spoken + ". " + actions.hint, scale: scale)
                .frame(maxWidth: .infinity, alignment: .leading)
            if scrolled { Text(verbatim: form.place).lineLimit(1).truncationMode(.middle) }
            if desk.state == .saved && !desk.draft.isEmpty { Text("Saved").foregroundStyle(.secondary) }
            menu
        }.frame(height: layout.footer)
    }

    private var menu: some View {
        Menu {
            if form.allowed.contains(.partial) { Button("Send part…") { actions.begin(.part) } }
            if form.allowed.contains(.cannotDo) { Button("Cannot do…") { actions.begin(.cannot) } }
            if form.allowed.contains(.cancel) { Button("Cancel request…") { actions.begin(.cancel) } }
            Button("Open project") { session.openProject() }
            Toggle("Go on to the next request", isOn: $next)
            Toggle("Single-key shortcuts", isOn: $keys)
            Button("Verification info") { verify = true }
        } label: { Image(systemName: "ellipsis.circle").accessibilityLabel("More actions") }
        .menuStyle(.borderlessButton).fixedSize()
        .popover(isPresented: $verify) {
            ScrollView { Text(verbatim: form.verification(desk.draft)).textSelection(.enabled).padding() }
                .frame(width: 480, height: 320)
        }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: form.heading).fontWeight(.semibold).textSelection(.enabled)
            if let subtitle = form.subtitle { Text(verbatim: subtitle).foregroundStyle(.secondary) }
            if let message = scene.state ?? session.feedback { Text(verbatim: message).fontWeight(.medium) }
            DraftWarnings(desk: desk)
            if let retry = desk.retry, let info = try? AnswerStatement(retry, for: form) {
                Text(verbatim: info.retrySummary)
            }
            if scene.state == nil {
                actions.commands
                fields
                statement
                if !layout.opener && scene.look == nil { actions.options.id("options") }
            }
        }
    }

    @ViewBuilder private var fields: some View {
        if scene.text, let question = form.short {
            editor(scene.mode == .own ? "Your own answer" : "Your answer", question.id.opaqueID)
        }
        if let label = scene.mode.field(scene.requester) { editor(label, RequestDraft.note) }
        else if scene.note {
            Divider()
            editor("Note to \(scene.requester)", RequestDraft.note)
        }
        if scene.plan == nil, scene.options.isEmpty, !scene.text, let reason = scene.reason {
            Button(reason) { actions.goToMissing() }.buttonStyle(.link)
        }
    }

    private func editor(_ label: String, _ id: OpaqueID) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(verbatim: label).foregroundStyle(.secondary)
            TextField(label, text: session.binding(id), axis: .vertical)
                .textFieldStyle(.roundedBorder).focused($field, equals: id)
                .accessibilityLabel(label).accessibilityHint(desk.state == .saved ? "Saved" : "")
        }
    }

    @ViewBuilder private var statement: some View {
        if let statement = scene.statement, !statement.lines.isEmpty {
            Text(scene.mode.verb == .answer ? "You send" : "Also sent").fontWeight(.semibold)
            ForEach(Array(statement.lines.enumerated()), id: \.offset) { _, line in Text(verbatim: line).textSelection(.enabled) }
            Text(verbatim: statement.effect).fontWeight(.medium)
        }
    }

    private func showNote() {
        session.note = true
        session.reset()
        Task { @MainActor in field = RequestDraft.note }
    }

    @ViewBuilder private var alternatives: some View {
        if session.expanded || scene.mode != .answer {
            Button("Back") { session.back() }
        } else if scene.state == nil {
            if !scene.note && form.allowed.contains(.answer) { Button("Add a note") { showNote() } }
            if form.allowed.contains(.clarification) { Button("Ask a question…") { actions.begin(.ask) } }
            actions.snooze
        }
    }

    private func footer(_ proxy: ScrollViewProxy) -> some View {
        HStack(spacing: 8) {
            actions.primary
            if let more = layout.more { Text(verbatim: more).foregroundStyle(.secondary).lineLimit(1) }
            if session.expanded && layout.scroll && !scene.options.isEmpty {
                Button("Go to the options") { gate.reset(); proxy.scrollTo("options", anchor: .top) }
            }
            Spacer(minLength: 0)
            alternatives
        }
        .frame(height: layout.footer)
    }
}
