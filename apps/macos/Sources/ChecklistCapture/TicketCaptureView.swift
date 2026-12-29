import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

@MainActor
public struct TicketCaptureView: View {
    public static let windowID = "capture"
    let projects: [CaptureProject]
    let presentation: CapturePresentation
    let open: (WatchID) -> Void
    let close: () -> Void
    @StateObject private var editorState: RetainedState<CaptureEditor>
    @StateObject private var receiverState: RetainedState<CaptureInputReceiver>
    @State private var lifecycleBinding = UUID()
    @FocusState private var titleFocused: Bool
    @Environment(\.commitEntry) private var commitEntry

    private var editor: CaptureEditor { editorState.value }
    private var receiver: CaptureInputReceiver { receiverState.value }

    public init(client: ChecklistClient, projects: [CaptureProject], presentation: CapturePresentation = .init(),
                open: @escaping (WatchID) -> Void, close: @escaping () -> Void) {
        self.projects = projects
        self.presentation = presentation
        self.open = open
        self.close = close
        _editorState = StateObject(wrappedValue: RetainedState(CaptureEditor(client: client, draftID: presentation.draftID)))
        _receiverState = StateObject(wrappedValue: RetainedState(CaptureInputReceiver(inputs: presentation.inputs)))
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            Text("New ticket").checklistFont(.title)
            ScrollView { content.padding(.trailing, Spacing.small) }
            if let issue = editor.issue { Text(issue).foregroundStyle(.orange).checklistFont(.caption) }
            buttons
        }
        .padding(Spacing.page)
        .frame(width: 510)
        .frame(minHeight: 420, idealHeight: 570, maxHeight: 640)
        .interactiveDismissDisabled()
        .task { await restore() }
        .task(id: project?.id.opaqueID) { await editor.readProject(project) }
        .onAppear(perform: bind)
        .onDisappear(perform: unbind)
        .onChange(of: editor.draft) { _, value in Task { await editor.saveEdits(value) } }
        .onChange(of: editor.busy) { _, busy in if !busy { acceptPresentation() } }
        .onChange(of: presentation.inputs) { _, inputs in
            receiver.inputs = inputs
            acceptPresentation()
        }
    }

    @ViewBuilder private var content: some View {
        if !editor.loaded {
            loading
        } else if project != nil || editor.draft.project.isEmpty {
            form
        } else {
            Text("This draft’s project is unavailable.").foregroundStyle(.secondary)
            if editor.canChangeProject { projectPicker }
            else if editor.canEdit && editor.draft.attachmentCount > 0 { unavailableFileControls }
        }
    }

    @ViewBuilder private var loading: some View {
        if editor.issue == nil { ProgressView("Loading draft…") }
        else { Button("Retry Draft Load", action: requestRestore) }
    }

    private var unavailableFileControls: some View {
        Button("Remove Queued Files", role: .destructive, action: removeQueuedFiles)
    }

    private func removeQueuedFiles() {
        Task { await editor.removeQueuedFiles() }
    }

    private func requestRestore() { Task { await restore() } }

    private var form: some View {
        @Bindable var state = editor
        return VStack(alignment: .leading, spacing: Spacing.control) {
            projectPicker
            CaptureEpicPicker(editor: editor).disabled(!editor.canEdit || project?.archived != false)
            TextField("Title", text: $state.draft.title).focused($titleFocused).disabled(!editor.canEdit)
            CaptureStarterFieldsView(editor: editor).disabled(!editor.canEdit)
            TextField("Brief", text: $state.draft.brief, axis: .vertical)
                .lineLimit(4...9).disabled(!editor.canEdit)
            CaptureFilesView(editor: editor)
        }
        .textFieldStyle(.roundedBorder)
    }

    private var projectPicker: some View {
        let selection = Binding(get: { editor.draft.project.opaqueID }, set: { editor.draft.changeProject($0.rawValue) })
        return Picker("Project", selection: selection) {
            Text("Choose a project").tag("".opaqueID)
            if let project, project.archived { Text(project.title + " (Archived)").tag(project.id.opaqueID) }
            ForEach(projects.filter { !$0.archived }, id: \.identity) { row in Text(row.title).tag(row.id.opaqueID) }
        }
        .disabled(!editor.canChangeProject)
    }

    private var buttons: some View {
        HStack {
            Button("Save and Close", action: requestClose)
                .keyboardShortcut(.cancelAction).disabled(editor.busy || receiver.draining)
            Spacer()
            submitButton
        }
    }

    private var canPressSubmit: Bool {
        editor.canSubmit && canWriteProject && !receiver.draining && !receiver.hasUnattemptedInputs
    }

    @ViewBuilder private var submitButton: some View {
        let button = CommitButton(submitLabel, key: "create-ticket", entry: commitEntry,
                                  style: (true, false, canPressSubmit), action: requestSubmit)
        if commitEntry == .native {
            button.keyboardShortcut(.return, modifiers: .command)
        } else {
            button
        }
    }

    private var submitLabel: String {
        if editor.draft.created != nil { return "Finish Attachments" }
        return editor.draft.pending ? "Check Creation" : "Create Draft"
    }

    private var project: CaptureProject? {
        projects.first { $0.id.opaqueID == editor.draft.project.opaqueID }
    }

    private var canWriteProject: Bool {
        guard let project else { return false }
        return !project.archived || editor.draft.pending || editor.draft.created != nil
    }

    private func restore() async {
        await editor.restore(initialProject: presentation.initialProject, initialEpic: presentation.initialEpic)
        titleFocused = editor.canEdit
        acceptPresentation()
    }

    private func requestClose() {
        guard !receiver.draining else { return }
        Task { if await editor.flush() { close() } }
    }

    private func requestSubmit() {
        guard canWriteProject, !receiver.draining, !receiver.hasUnattemptedInputs else { return }
        Task {
            guard let ticket = await editor.submit() else { return }
            open(ticket)
            close()
        }
    }

    private func bind() {
        presentation.lifecycle?.binding = lifecycleBinding
        presentation.lifecycle?.requestClose = requestClose
        presentation.lifecycle?.requestSubmit = requestSubmit
        presentation.lifecycle?.saveForQuit = saveBeforeQuit
    }

    private func unbind() {
        guard presentation.lifecycle?.binding == lifecycleBinding else { return }
        presentation.lifecycle?.binding = nil
        presentation.lifecycle?.requestClose = nil
        presentation.lifecycle?.requestSubmit = nil
        presentation.lifecycle?.saveForQuit = nil
    }

    private func saveBeforeQuit() async -> Bool {
        await editor.flushPresentedInputs(waiting: !receiver.inputs.isEmpty, draining: receiver.draining)
    }

    private func acceptPresentation() {
        Task {
            await receiver.drain(using: editor) { presentation.lifecycle?.didProcessInput?($0) }
        }
    }
}

private extension CaptureProject {
    var identity: OpaqueID { id.opaqueID }
}
