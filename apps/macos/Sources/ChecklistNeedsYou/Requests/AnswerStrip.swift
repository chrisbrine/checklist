import ChecklistOwner
import ChecklistTrustedControls
import SwiftUI
import ChecklistStyle

package extension EnvironmentValues {
    @Entry var requestProjectNames: [OpaqueID: String] = [:]
}

package struct AnswerStrip: View {
    let session: AnswerSession
    @Environment(\.checklistTextScale) private var scale
    @Environment(\.requestProjectNames) private var names
    @State private var measured: CGFloat?
    @State private var size = CGSize(width: 900, height: 598)
    package init(session: AnswerSession) { self.session = session }

    private func unavailable(_ desk: RequestDesk) -> some View {
        VStack(alignment: .leading) {
            Text("This request is no longer available.")
            if !desk.draft.isEmpty { ScrollView { Text(verbatim: desk.draft.plainText).textSelection(.enabled) } }
            if desk.result?.isPending == true { Text("It is not certain that this answer arrived.") }
            DraftWarnings(desk: desk)
        }.padding()
    }

    package var body: some View {
        let desk = session.desk
        if desk.unavailable {
            unavailable(desk)
        } else if let form = desk.request, !form.allowed.isEmpty || desk.changed {
            let scene = AnswerScene(session, form, project: names[desk.target.project], measured: measured)
            let layout = AnswerLayout(scene, size: size, scale: min(1.8, max(1, scale)),
                                      open: session.expanded, draft: desk.draft)
            VStack(spacing: 0) {
                if let visit = desk.viewing, !session.expanded {
                    InspectionViewer(visit: visit, desk: desk, gate: session.gate).id(visit.id)
                }
                AnswerBar(session: session, scene: scene, layout: layout, measured: $measured)
                    .background(StripBounds(size: $size))
            }
        } else if let visit = desk.viewing {
            InspectionViewer(visit: visit, desk: desk, gate: session.gate)
                .background(StripSurface(gate: session.gate))
                .onAppear { session.gate.current = { desk.viewing?.id == visit.id && desk.request?.allowed.isEmpty == true } }
                .onExitCommand { desk.closeViewer(session.gate) }.id(visit.id)
        }
    }
}

private struct AnswerBar: View {
    let session: AnswerSession
    let scene: AnswerScene
    let layout: AnswerLayout
    @Binding var measured: CGFloat?
    @Environment(\.colorScheme) private var scheme
    @State private var showActions = false
    @State private var bottom = CGFloat.infinity
    private var atEnd: Bool { bottom <= layout.viewport + 1 }
    private var detail: Color { Color(nsColor: StripInk(dark: scheme == .dark).detail) }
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
        .sheet(isPresented: Binding(get: { session.showsPending }, set: { session.showsPending = $0; session.feedback = nil })) {
            UncertainAnswers(desk: desk)
        }
        .onAppear { configure() }
        .onChange(of: signature) { configure() }
        .onDisappear { gate.current = { false }; gate.handleKey = { _ in false }; desk.permission?.revoke() }
    }

    private var scrolling: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 6) {
                content.fixedSize(horizontal: false, vertical: true)
                    .onGeometryChange(for: CGFloat.self) { ceil($0.size.height) } action: { measured = $0 }
                if scene.state == nil && !layout.opener && scene.look == nil { actions.options.id("options") }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .named("strip")) } action: { box in
                gate.reset()
                scrolled = box.minY < -8
                bottom = box.maxY
            }
        }.coordinateSpace(name: "strip")
    }

    private var signature: String {
        [scene.version.uuidString, scene.generation.uuidString, String(describing: layout),
         scene.state ?? "", scene.mode.button, scene.note.description, session.feedback ?? "",
         desk.state.rawValue, keys.description, scene.spoken, atEnd.description].joined(separator: "|")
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
        if closes(event, flags) { return dismissTopView() }
        guard flags.isEmpty, let focused = gate.focusedKey else { return false }
        if event.keyCode == 48 && focused == "title" { gate.focus(actions.first); return true }
        guard keys, !event.isARepeat else { return false }
        return shortcut(event, focused)
    }

    private func dismissTopView() -> Bool {
        if desk.viewing != nil { desk.closeViewer(gate); return true }
        guard session.expanded || scene.mode != .answer else { return false }
        session.back()
        return true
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
            HostButton(gate: gate, key: "title", title: scrolled ? form.heading : scene.place, help: scene.spoken)
                .label(scene.spoken + ". " + actions.hint, scale: scale)
                .frame(maxWidth: .infinity, alignment: .leading)
            if scrolled { Text(verbatim: scene.place).lineLimit(1).truncationMode(.middle) }
            if desk.state == .saved && !desk.draft.isEmpty { Text("Saved").foregroundStyle(detail) }
            menu
        }.frame(height: layout.footer)
    }

    private var menu: some View {
        HostButton(gate: gate, key: "more", title: "⋯") { showActions = true }
            .label("More actions", scale: scale)
            .popover(isPresented: $showActions) { actionMenu }
    }

    private func menuEntry(_ name: String, _ action: @escaping () -> Void) -> some View {
        Button(name) { showActions = false; action() }
    }

    private var actionMenu: some View {
        VStack(alignment: .leading, spacing: 10) {
            if form.allowed.contains(.partial) { menuEntry("Send part…") { actions.begin(.part) } }
            if form.allowed.contains(.cannotDo) { menuEntry("Cannot do…") { actions.begin(.cannot) } }
            if form.allowed.contains(.cancel) { menuEntry("Cancel request…") { actions.begin(.cancel) } }
            menuEntry("Open project") { session.openProject() }
            Toggle("Go on to the next request", isOn: $next)
            Toggle("Single-key shortcuts", isOn: $keys)
            DisclosureGroup("Verification info") {
                ScrollView { Text(verbatim: form.verification(desk.draft)).textSelection(.enabled) }
                    .frame(width: 460, height: 280)
            }
        }
        .buttonStyle(.plain).padding()
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: form.heading).fontWeight(.semibold).textSelection(.enabled)
            if let subtitle = form.subtitle { Text(verbatim: subtitle).foregroundStyle(detail) }
            if let message = scene.state ?? session.feedback { Text(verbatim: message).fontWeight(.medium) }
            DraftWarnings(desk: desk)
            if let retry = desk.retry, let info = try? AnswerStatement(retry, for: form) {
                Text(verbatim: info.retrySummary)
            }
            if scene.state == nil {
                actions.commands
                fields
                statement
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
            Text(verbatim: label).foregroundStyle(detail)
            TextField("", text: session.binding(id), axis: .vertical)
                .textFieldStyle(.roundedBorder).focused($field, equals: id)
                .accessibilityLabel(label).accessibilityHint(desk.state == .saved ? "Saved" : "")
        }
    }

    @ViewBuilder private var statement: some View {
        if let statement = scene.statement, !scene.shownLines.isEmpty {
            Text(scene.mode.verb == .answer ? "You send" : "Also sent").fontWeight(.semibold)
            ForEach(Array(scene.shownLines.enumerated()), id: \.offset) { _, line in Text(verbatim: line).textSelection(.enabled) }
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
            actions.button("Back") { session.back() }
        } else if scene.state == nil {
            if !scene.note && form.allowed.contains(.answer) { actions.button("Add a note") { showNote() } }
            if form.allowed.contains(.clarification) { actions.button("Ask a question…") { actions.begin(.ask) } }
            actions.snooze
        }
    }

    private func footer(_ proxy: ScrollViewProxy) -> some View {
        HStack(spacing: 8) {
            actions.primary
            if let more = layout.more, !atEnd { Text(verbatim: more).foregroundStyle(detail).lineLimit(1) }
            if session.expanded && layout.scroll && !scene.options.isEmpty && !atEnd {
                actions.button("Go to the options") { gate.reset(); proxy.scrollTo("options", anchor: .top) }
            }
            Spacer(minLength: 0)
            alternatives
        }
        .frame(height: layout.footer)
    }
}
