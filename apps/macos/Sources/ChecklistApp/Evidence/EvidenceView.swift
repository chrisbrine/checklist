import ChecklistTransport
import Quartz
import SwiftUI

struct EvidenceView: View {
    let target: EvidenceTarget
    let client: ChecklistClient?
    let connected: Bool
    @State private var pending: EvidenceRepresentation?
    @State private var file: EvidenceFile?
    @State private var issue: WatchIssue?
    @State private var showQuickLook = false

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            heading(target.name)
            facts(target.metadata, fields: ["source", "revision", "object_version", "sha256", "availability"])
            if target.mode != nil && target.mode != "managed" {
                Text("The original is on its source machine.").foregroundStyle(.secondary)
            }
            HStack {
                Button("Preview") { select(.preview) }
                Button("Original") { select(.original) }
                Button("Quick Look") { showQuickLook.toggle() }
                    .disabled(file == nil || !connected)
            }
            .disabled(!connected || client == nil)
            if pending != nil && file == nil && issue == nil { ProgressView("Verifying file…") }
            if let issue { Text(issue.title).foregroundStyle(.secondary) }
            if let file {
                verifiedFile(file)
            }
        }
        .task(id: pending) {
            await readSelection()
        }
        .onChange(of: connected) { _, live in if !live { clear() } }
        .onDisappear(perform: clear)
    }

    private func readSelection() async {
        guard let pending, let client, connected else { return }
        do {
            let verified = try await EvidenceReader(client: client).read(target, as: pending)
            guard !Task.isCancelled else { verified.discard(); return }
            file = verified
            showQuickLook = pending == .preview
        } catch is CancellationError {
            return
        } catch {
            guard !Task.isCancelled else { return }
            issue = WatchIssue(error)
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
        if showQuickLook {
            EvidenceQuickLook(url: file.url)
                .frame(height: 360)
                .id(file.url)
                .accessibilityLabel("Quick Look preview of \(target.name)")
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

struct EvidenceQuickLook: NSViewRepresentable {
    let url: URL

    func makeNSView(context: Context) -> QLPreviewView {
        let view = QLPreviewView(frame: .zero, style: .normal) ?? QLPreviewView()
        view.autostarts = true
        return view
    }

    func updateNSView(_ view: QLPreviewView, context: Context) {
        view.previewItem = url as NSURL
    }

    static func dismantleNSView(_ view: QLPreviewView, coordinator: ()) {
        view.previewItem = nil
        view.close()
    }
}
