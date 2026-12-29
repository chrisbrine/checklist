import AVFoundation
import ChecklistOwner
import ChecklistStyle
import ChecklistTrustedControls
import PDFKit
import SwiftUI
import UniformTypeIdentifiers

struct EvidenceVisit: Identifiable {
    let id = UUID()
    let presentation: String
    let files: [EvidenceTarget]
}

extension RequestDesk {
    package var evidence: [EvidenceTarget] {
        guard let request else { return [] }
        return request.evidence + request.previousEvidence
    }

    package func look(at files: [Int]) {
        guard request != nil, fresh, !changed, (1...2).contains(files.count), Set(files).count == files.count else { return }
        let all = evidence
        guard files.allSatisfy(all.indices.contains) else { return }
        viewing = EvidenceVisit(presentation: presentation, files: files.map { all[$0] })
        version = UUID()
        permission?.revoke()
    }

    func closeViewer(_ gate: StripGuard) {
        viewing = nil
        gate.reset()
        gate.focus(request?.evidence.contains { !inspected.contains($0) } == true ? "look" : "title")
    }

    fileprivate func credit(_ target: EvidenceTarget, _ file: EvidenceFile, visit: EvidenceVisit) {
        guard request?.allowed.isEmpty == false, visit.id == viewing?.id, visit.presentation == presentation, visit.files.contains(target),
              request?.evidence.contains(target) == true, file.representation == .original,
              file.version == target.objectVersion, file.sha256 == target.sha256 else { return }
        inspected.insert(target)
        version = UUID()
    }
}

struct LookWitness {
    enum Kind { case image, video, pdf, text, quickLook }
    let kind: Kind
    var drawn = false
    var played = false
    private var start: TimeInterval?
    private var previous: TimeInterval?

    init(_ kind: Kind) { self.kind = kind }

    mutating func sample(_ time: TimeInterval, clear: Bool, size: CGSize) -> Bool {
        guard clear, drawn, size.width >= 240, size.height >= 180, kind != .video || played else {
            start = nil
            return false
        }
        if let previous, time - previous > 0.12 || time < previous { start = nil }
        previous = time
        if start == nil { start = time }
        return time >= (start ?? time) + 1
    }
}

struct InspectionViewer: View {
    let visit: EvidenceVisit
    let desk: RequestDesk
    let gate: StripGuard
    @Environment(\.checklistTextScale) private var scale

    var body: some View {
        VStack(spacing: 4) {
            HStack {
                ForEach(visit.files, id: \.self) { InspectionPane(target: $0, desk: desk, visit: visit, gate: gate) }
            }
            HostButton(gate: gate, key: "close-viewer", title: "Close viewer") { desk.closeViewer(gate) }
                .label("Close viewer", scale: scale)
        }
        .checklistFont(.body).buttonStyle(AnswerAuxiliaryStyle())
        .padding(8).frame(minHeight: 220 + 74 * scale, maxHeight: 400)
    }
}

private struct InspectionPane: View {
    let target: EvidenceTarget
    let desk: RequestDesk
    let visit: EvidenceVisit
    @State private var original: EvidenceFile?
    @State private var content: InspectionContent?
    @State private var failed = false
    @State private var missed: FileIssue?
    @State private var isRepeated = false
    /// Counts what the owner asks for again.
    @State private var attempt = 0
    @State private var eligible = false
    let gate: StripGuard
    @State private var frames = false
    @Environment(\.checklistTextScale) private var scale
    private var key: String { target.attachment + "-" + String(target.objectVersion ?? 0) }

    var body: some View {
        VStack(spacing: 4) {
            let prefix = visit.files.count == 1 ? "" : target.isRetained ? "Before · " : "Now · "
            Text(verbatim: prefix + target.name.stripText).fontWeight(.semibold).lineLimit(1).truncationMode(.middle)
            if let missed { problem(missed) }
            else if failed { Text("This file could not be shown") }
            else if let content, let original {
                image(content, original)
                controls(content, original)
            } else { FileProgress("Verifying file…", isRepeated: isRepeated) }
        }
        .task(id: attempt) { await open() }
        .onDisappear {
            content?.player?.pause()
            original?.discard()
            original = nil
            gate.reset()
        }
    }

    @ViewBuilder private func problem(_ issue: FileIssue) -> some View {
        Text(issue.text)
        if issue.canRetry { Button("Try again") { (missed, attempt) = (nil, attempt + 1) } }
    }

    @ViewBuilder private func image(_ content: InspectionContent, _ original: EvidenceFile) -> some View {
        Group {
            if frames { EvidenceFramePreview(url: original.url) }
            else if content.kind == .quickLook { EvidenceQuickLook(url: original.url) }
            else { InspectionDrawing(content: content, scale: scale).id(scale) }
        }
        .frame(minWidth: 240, maxWidth: .infinity, minHeight: 180, maxHeight: .infinity)
        .background(InspectionBounds(content: content))
        .task(id: frames) {
            guard !frames else { content.witness = LookWitness(content.kind); return }
            while !Task.isCancelled {
                let ready = content.observe(content.surface)
                if content.player?.status == .failed { failed = true; return }
                if eligible != ready { eligible = ready; gate.reset() }
                if ready && content.kind != .quickLook {
                    desk.credit(target, original, visit: visit)
                    return
                }
                try? await Task.sleep(for: .milliseconds(40))
            }
        }
    }

    @ViewBuilder private func controls(_ content: InspectionContent, _ original: EvidenceFile) -> some View {
        if content.kind == .image { Toggle("Frames and sprite sheet", isOn: $frames).toggleStyle(.switch).fixedSize() }
        if let player = content.player {
            HStack {
                control("Play") { content.witness.played = true; player.play() }
                control("Pause") { player.pause() }
                control("Restart") { player.seek(to: .zero); player.play() }
            }
        }
        if desk.inspected.contains(target) { Label("Looked at", systemImage: "checkmark") }
        else if target.isRetained { Text("Earlier version") }
        else if desk.request?.allowed.isEmpty == true { Text("Read only") }
        else if frames { Text("Return to the original to inspect it.") }
        else if content.kind == .quickLook && eligible {
            control("I have looked at this file") {
                if content.observe(content.surface) { desk.credit(target, original, visit: visit) }
            }
        } else { Text(verbatim: "Looking at " + target.name.quotedOption + "…").lineLimit(1).truncationMode(.middle) }
    }

    private func control(_ name: String, action: @escaping () -> Void) -> some View {
        HostButton(gate: gate, key: name + key, title: name, activate: action).label(name, scale: scale)
    }

    private var pinnedBytes: Int64? {
        guard let form = desk.request else { return nil }
        let current = form.record["inspection_targets"].array + form.review["inspection_targets"].array
        let all = current + form.previousEvidenceRows
        return all.first { row in
            let id = row.text("attachment_id", "artifact_id")
            return id.opaqueID == target.attachment.opaqueID && row["object_version"].integer == target.objectVersion
        }?["size"].integer
    }

    private func open() async {
        isRepeated = false
        do {
            let file = try await readTwice { try await EvidenceReader(client: desk.client).read(target, as: .original) } before: { isRepeated = true }
            guard !Task.isCancelled, visit.id == desk.viewing?.id, target.objectVersion == file.version,
                  target.sha256 == file.sha256 else { file.discard(); failed = true; return }
            original = file
            content = try InspectionContent(file.url, name: target.name, bytes: pinnedBytes)
        } catch {
            guard !Task.isCancelled else { return }
            missed = FileIssue(error, isRepeated: isRepeated) { _ in "This file could not be shown" }
        }
    }
}

@MainActor
final class InspectionContent {
    var witness = LookWitness(.quickLook)
    var kind: LookWitness.Kind { witness.kind }
    var picture: NSImage?
    var pdf: PDFDocument?
    weak var surface: NSView?
    var player: AVPlayer?
    var video: AVPlayerLayer?
    var text: String?
    weak var canvas: NSView?

    init(_ url: URL, name: String, bytes: Int64? = nil) throws {
        let size = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
        guard size > 0 else { throw WatchIssue.missing }
        guard (bytes ?? Int64(size)) == Int64(size) else { throw WatchIssue.changed }
        try load(url, ext: (name as NSString).pathExtension.lowercased())
    }

    private func load(_ url: URL, ext: String) throws {
        let type = UTType(filenameExtension: ext) ?? .data
        if type.conforms(to: .pdf) {
            guard let document = PDFDocument(url: url), document.page(at: 0) != nil else { throw WatchIssue.missing }
            witness = LookWitness(.pdf)
            pdf = document
        } else if ext == "svg" || type.conforms(to: .image) {
            try loadImage(url, svg: ext == "svg")
        } else if type.conforms(to: .text) || ["ts", "tsx", "md"].contains(ext) {
            let data = try Data(contentsOf: url, options: .mappedIfSafe)
            if let lines = Self.decode(data) { witness = LookWitness(.text); text = lines }
            else if ext == "ts" { loadVideo(url) }
            else { throw WatchIssue.missing }
        } else if type.conforms(to: .movie) { loadVideo(url) }
    }

    private func loadImage(_ url: URL, svg: Bool) throws {
        guard let image = NSImage(contentsOf: url), image.isValid, image.size.width > 0, image.size.height > 0 else {
            if svg { return }
            throw WatchIssue.missing
        }
        witness = LookWitness(.image)
        picture = image
    }

    private func loadVideo(_ url: URL) {
        witness = LookWitness(.video)
        player = AVPlayer(url: url)
        video = AVPlayerLayer(player: player)
    }

    private static func decode(_ data: Data) -> String? {
        let bom = data.starts(with: [0xff, 0xfe]) || data.starts(with: [0xfe, 0xff])
        let value = String(data: data, encoding: bom ? .utf16 : .utf8) ?? String(data: data, encoding: .isoLatin1)
        guard let value, !value.isEmpty, !value.utf8.contains(0) else { return nil }
        return value
    }

    func observe(_ surface: NSView?) -> Bool {
        guard let surface else { witness = LookWitness(kind); return false }
        if let video { witness.drawn = video.isReadyForDisplay && player?.status == .readyToPlay }
        if kind == .quickLook { witness.drawn = true }
        let visible = canvas ?? surface
        let inFront = kind == .quickLook || centeredHit(visible)
        return witness.sample(ProcessInfo.processInfo.systemUptime, clear: inFront && StripVisibility.clear(visible),
                              size: visible.bounds.size)
    }

    private func centeredHit(_ view: NSView) -> Bool {
        guard let canvas, let content = view.window?.contentView else { return false }
        let midpoint = CGPoint(x: view.bounds.midX, y: view.bounds.midY)
        let hit = content.hitTest(view.convert(midpoint, to: content.superview))
        return hit === canvas || hit?.isDescendant(of: canvas) == true
    }
}

private struct InspectionBounds: NSViewRepresentable {
    let content: InspectionContent
    func makeNSView(context: Context) -> NSView { NSView() }
    func updateNSView(_ view: NSView, context: Context) { content.surface = view }
}
