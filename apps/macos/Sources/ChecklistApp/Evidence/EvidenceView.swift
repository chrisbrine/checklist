import AppKit
import ChecklistStyle
import ChecklistTransport
import SwiftUI
import UniformTypeIdentifiers

public struct EvidenceView: View {
    let target: EvidenceTarget
    let client: ChecklistClient?
    let connected: Bool
    let inspect: ((EvidenceFile) -> AnyView)?
    @State private var pending: EvidenceRepresentation?
    @State private var file: EvidenceFile?
    @State private var issue: FileIssue?
    @State private var isRepeated = false
    /// Counts what the owner asks for again.
    @State private var attempt = 0
    @State private var showQuickLook = false

    public init(target: EvidenceTarget, client: ChecklistClient?, connected: Bool, inspect: ((EvidenceFile) -> AnyView)? = nil) {
        self.target = target
        self.client = client
        self.connected = connected
        self.inspect = inspect
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            heading(target.name)
            facts(target.metadata, fields: ["source", "revision", "object_version", "sha256", "availability"])
            if target.mode != nil && target.mode != "managed" {
                Text("The original is on its source machine.").foregroundStyle(.secondary)
            }
            controls
            if pending != nil && file == nil && issue == nil { FileProgress("Verifying file…", isRepeated: isRepeated, stop: clear) }
            if let issue { problem(issue) }
            if let file {
                verifiedFile(file)
            }
        }
        .task(id: [pending?.rawValue ?? "", String(attempt)]) {
            await readSelection()
        }
        .onChange(of: connected) { _, live in if !live { clear() } }
        .onDisappear(perform: clear)
    }

    @ViewBuilder private func problem(_ issue: FileIssue) -> some View {
        Text(issue.text).foregroundStyle(.secondary)
        if issue.canRetry { Button("Try again") { (self.issue, attempt) = (nil, attempt + 1) } }
    }

    private var controls: some View {
        HStack {
            if target.retained == nil { Button("Preview") { select(.preview) } }
            Button("Original") { select(.original) }
            Button("Quick Look") { showQuickLook.toggle() }.disabled(file == nil || !connected)
        }
        .disabled(!connected || client == nil)
    }

    private func readSelection() async {
        isRepeated = false
        guard let pending, let client, connected else { return }
        do {
            let verified = try await readTwice { try await EvidenceReader(client: client).read(target, as: pending) } before: { isRepeated = true }
            guard !Task.isCancelled else { verified.discard(); return }
            file = verified
            showQuickLook = pending == .preview
        } catch is CancellationError {
            return
        } catch {
            guard !Task.isCancelled else { return }
            issue = FileIssue(error, isRepeated: isRepeated) { WatchIssue($0).title }
        }
    }

    @ViewBuilder
    private func verifiedFile(_ file: EvidenceFile) -> some View {
        Text("\(label(file.representation.rawValue)) · version \(file.version)")
        Text(file.sha256).font(.callout.monospaced()).textSelection(.enabled)
        if !file.released {
            Text("The server did not confirm release. The hold expires automatically.")
                .foregroundStyle(.secondary)
        }
        if connected {
            Menu("Open file") {
                Button("Open with default app") { NSWorkspace.shared.open(file.url) }
                Button("Open in…") { chooseApp(for: file) }
            }
            if let inspect, file.representation == .original { inspect(file).id(file.url) }
        }
        if showQuickLook {
            EvidenceQuickLook(url: file.url)
                .frame(height: 360)
                .id(file.url)
                .accessibilityLabel("Quick Look preview of \(target.name)")
        }
    }

    private func chooseApp(for file: EvidenceFile) {
        EvidenceAppChooser.pick { app in
            guard connected, self.file?.url == file.url else { return }
            NSWorkspace.shared.open([file.url], withApplicationAt: app, configuration: NSWorkspace.OpenConfiguration())
        }
    }

    private func select(_ representation: EvidenceRepresentation) {
        guard pending != representation else { showQuickLook = file != nil; return }
        clear()
        pending = representation
    }

    private func clear() {
        pending = nil
        showQuickLook = false
        file?.discard()
        file = nil
        issue = nil
    }
}


package enum EvidenceAppChooser {
    @MainActor
    package static func pick(_ chosen: @escaping @MainActor (URL) -> Void) {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.application]
        panel.directoryURL = URL(filePath: "/Applications")
        panel.prompt = "Open"
        panel.begin { response in
            guard response == .OK, let app = panel.url else { return }
            Task { @MainActor in chosen(app) }
        }
    }
}

package extension EvidenceTarget {
    /// Builds a strict verified target from a host-resolved displayed file handle (version + SHA-256).
    static func displayedFile(
        ticket: WatchID,
        attachment: String,
        object: (version: Int64, digest: String),
        name: String
    ) -> EvidenceTarget? {
        guard object.version > 0, EvidenceTarget.isDigest(object.digest) else { return nil }
        let row: WatchValue = .object([
            "attachment_id": .string(attachment),
            "project_id": .string(ticket.project),
            "task_id": .string(ticket.id),
            "object_version": .integer(object.version),
            "sha256": .string(object.digest),
            "name": .string(name),
        ])
        return EvidenceTarget(row, ticket: ticket, reference: true)
    }
}
