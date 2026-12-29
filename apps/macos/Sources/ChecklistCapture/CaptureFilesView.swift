import AppKit
import ChecklistStyle
import ChecklistTransport
import SwiftUI
import UniformTypeIdentifiers

struct CaptureFilesView: View {
    let editor: CaptureEditor
    @State private var targeted = false
    @State private var selecting = false
    @State private var generation = UUID()
    @State private var importDestination: OpaqueID?
    @State private var importIdentity: UUID?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            heading("Attachments")
            selectionButtons
            Text("Pasted or dropped files are copied. Linked files stay on this Mac.")
                .checklistFont(.caption).foregroundStyle(.secondary)
            fileRows
        }
        .padding(Spacing.control)
        .background(targeted ? Color.accentColor.opacity(0.12) : Card.background,
                    in: RoundedRectangle(cornerRadius: Radius.medium))
        .fileImporter(isPresented: $selecting, allowedContentTypes: [.item], allowsMultipleSelection: true, onCompletion: importFiles)
        .onDrop(of: [.fileURL, .image], isTargeted: $targeted, perform: acceptDrop)
        .onDisappear(perform: clearImport)
    }

    private var selectionButtons: some View {
        HStack {
            Button("Add Copies…", systemImage: "paperclip", action: chooseFiles)
            Button("Link File…", systemImage: "link", action: chooseReference)
                .disabled(editor.draft.project.isEmpty)
                .help("Link a file in the project folder without uploading it.")
            Button("Paste Image or Files", systemImage: "clipboard", action: requestPaste)
                .help("Paste an image or files as managed copies.")
        }
        .controlSize(.small)
        .disabled(!editor.canEdit)
    }

    @ViewBuilder private var fileRows: some View {
        ForEach(editor.draft.files ?? []) { file in row(file) }
        ForEach(editor.draft.references ?? []) { reference in referenceRow(reference) }
    }

    private func referenceRow(_ reference: CaptureReference) -> some View {
        HStack {
            Label(reference.name, systemImage: "link").lineLimit(1)
            Spacer()
            Text("On this Mac").foregroundStyle(.secondary)
            Button("Remove \(reference.name)", systemImage: "xmark.circle") {
                Task { await editor.removeReference(reference) }
            }
            .labelStyle(.iconOnly).buttonStyle(.borderless)
            .disabled(!editor.canRemoveReference)
        }
        .checklistFont(.caption)
    }

    private func row(_ file: StagedTicketAttachment) -> some View {
        HStack {
            Label(file.name, systemImage: "doc").lineLimit(1)
            Spacer()
            Button("Remove \(file.name)", systemImage: "xmark.circle") { remove(file) }
                .labelStyle(.iconOnly)
                .buttonStyle(.borderless)
                .disabled(!editor.canEdit)
        }
        .checklistFont(.caption)
    }

    private func chooseReference() {
        let view = generation
        Task {
            await editor.chooseReference {
                guard view == generation else { return nil }
                let panel = NSOpenPanel()
                panel.resolvesAliases = false
                panel.prompt = "Keep on Mac"
                panel.message = "Choose a file in the project folder. Only a link will be attached."
                guard await panel.begin() == .OK, view == generation else { return nil }
                return panel.url
            }
        }
    }

    private func chooseFiles() {
        importDestination = editor.draft.project.opaqueID
        importIdentity = editor.draft.identity
        selecting = true
    }

    private func importFiles(_ result: Result<[URL], Error>) {
        guard let importDestination, importDestination == editor.draft.project.opaqueID,
              importIdentity == editor.draft.identity else {
            editor.report(ClientError.stale)
            return
        }
        clearImport()
        switch result {
        case .success(let urls): Task { await editor.addFiles(urls.map(CaptureSelection.file)) }
        case .failure(let error): editor.report(error)
        }
    }

    private func requestPaste() { Task { await editor.pasteFiles() } }

    private func clearImport() {
        generation = UUID()
        importDestination = nil
        importIdentity = nil
    }

    private func remove(_ file: StagedTicketAttachment) { Task { await editor.removeFile(file) } }

    private func acceptDrop(_ providers: [NSItemProvider]) -> Bool {
        guard editor.canEdit, !providers.isEmpty else { return false }
        guard providers.count + editor.draft.attachmentCount <= 20 else {
            editor.report(CaptureInputError.tooManyFiles)
            return false
        }
        let destination = editor.draft.project.opaqueID
        let identity = editor.draft.identity
        let view = generation
        Task { await loadDrop(providers, destination: destination, identity: identity, view: view) }
        return true
    }

    private func loadDrop(_ providers: [NSItemProvider], destination: OpaqueID, identity: UUID, view: UUID) async {
        var selections: [CaptureSelection] = []
        for provider in providers {
            if let selection = await Self.load(provider) { selections.append(selection) }
        }
        guard generation == view, editor.canEdit, editor.draft.identity == identity,
              editor.draft.project.opaqueID == destination else {
            editor.report(ClientError.stale)
            return
        }
        if selections.isEmpty { editor.report(CaptureInputError.invalidFile) }
        else { await editor.addFiles(selections) }
    }

    private static func load(_ provider: NSItemProvider) async -> CaptureSelection? {
        if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
            let bytes = await loadData(provider, type: UTType.fileURL.identifier)
            return bytes.flatMap { URL(dataRepresentation: $0, relativeTo: nil) }.map(CaptureSelection.file)
        }
        guard let type = provider.registeredTypeIdentifiers.first(where: { UTType($0)?.conforms(to: .image) == true })
        else { return nil }
        return await loadData(provider, type: type).map(CaptureSelection.image)
    }

    private static func loadData(_ provider: NSItemProvider, type: String) async -> Data? {
        return await withCheckedContinuation { result in
            _ = provider.loadDataRepresentation(forTypeIdentifier: type) { data, _ in
                result.resume(returning: data)
            }
        }
    }
}

extension CaptureEditor {
    func pasteFiles() async {
        guard let input = CaptureInput.clipboard() else { report(CaptureInputError.noClipboardItem); return }
        await addFiles(input.selections)
    }
}
