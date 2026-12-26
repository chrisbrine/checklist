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

    fileprivate func credit(_ target: EvidenceTarget, _ file: EvidenceFile, visit: EvidenceVisit) {
        guard visit.id == viewing?.id, visit.presentation == presentation, visit.files.contains(target),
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
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack {
            HStack {
                ForEach(visit.files, id: \.self) { target in
                    InspectionPane(target: target, desk: desk, visit: visit)
                }
            }
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .padding()
        .frame(minWidth: 640, minHeight: 420)
    }
}

private struct InspectionPane: View {
    let target: EvidenceTarget
    let desk: RequestDesk
    let visit: EvidenceVisit
    @State private var original: EvidenceFile?
    @State private var content: InspectionContent?
    @State private var failed = false
    @State private var eligible = false
    @State private var gate = StripGuard()

    var body: some View {
        VStack {
            Text(verbatim: target.name.stripText).font(.headline)
            if failed { Text("This file could not be shown") }
            else if let content, let original {
                image(content, original)
                controls(content, original)
            } else { ProgressView("Verifying file…") }
        }
        .task { await open() }
        .onDisappear {
            content?.player?.pause()
            original?.discard()
            original = nil
            gate.current = { false }
        }
    }

    @ViewBuilder private func image(_ content: InspectionContent, _ original: EvidenceFile) -> some View {
        Group {
            if content.kind == .quickLook { EvidenceQuickLook(url: original.url) }
            else { InspectionDrawing(content: content) }
        }
        .frame(minWidth: 260, minHeight: 200, maxHeight: .infinity)
        .background(StripSurface(gate: gate))
        .task {
            gate.current = { true }
            while !Task.isCancelled {
                let ready = content.observe(gate.surface)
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
        if desk.inspected.contains(target) { Label("Looked at", systemImage: "checkmark") }
        else if target.isRetained { Text("Earlier version") }
        else if content.kind == .quickLook && eligible {
            HostButton(gate: gate, key: "witness", title: "I have looked at this file") {
                if content.observe(gate.surface) { desk.credit(target, original, visit: visit) }
            }
        } else {
            Text(verbatim: "Looking at " + target.name.quotedOption + "…")
            if let player = content.player {
                HostButton(gate: gate, key: "play", title: "Play") {
                    content.witness.played = true
                    player.play()
                }
            }
        }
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
        do {
            let file = try await EvidenceReader(client: desk.client).read(target, as: .original)
            guard !Task.isCancelled, visit.id == desk.viewing?.id, target.objectVersion == file.version,
                  target.sha256 == file.sha256 else { file.discard(); failed = true; return }
            original = file
            content = try InspectionContent(file.url, name: target.name, bytes: pinnedBytes)
        } catch { failed = true }
    }
}

@MainActor
final class InspectionContent {
    var witness: LookWitness
    var kind: LookWitness.Kind { witness.kind }
    var picture: NSImage?
    var player: AVPlayer?
    var video: AVPlayerLayer?
    var text: String?
    weak var canvas: NSView?

    init(_ url: URL, name: String, bytes: Int64? = nil) throws {
        let size = try Self.fileSize(url)
        guard size > 0 else { throw WatchIssue.missing }
        guard (bytes ?? Int64(size)) == Int64(size) else { throw WatchIssue.changed }
        let type = UTType(filenameExtension: (name as NSString).pathExtension) ?? .data
        if type.conforms(to: .pdf) {
            guard let page = PDFDocument(url: url)?.page(at: 0) else { throw WatchIssue.missing }
            witness = LookWitness(.pdf)
            picture = page.thumbnail(of: CGSize(width: 1400, height: 1800), for: .mediaBox)
        } else if type.conforms(to: .image) {
            guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
                  let image = CGImageSourceCreateImageAtIndex(source, 0, nil) else { throw WatchIssue.missing }
            witness = LookWitness(.image)
            picture = NSImage(cgImage: image, size: .zero)
        } else if type.conforms(to: .movie) {
            witness = LookWitness(.video)
            player = AVPlayer(url: url)
            video = AVPlayerLayer(player: player)
        } else if type.conforms(to: .text) {
            let stream = try FileHandle(forReadingFrom: url)
            defer { try? stream.close() }
            let data = try stream.read(upToCount: 64 * 1024) ?? Data()
            guard let lines = String(data: data, encoding: .utf8), !lines.isEmpty else { throw WatchIssue.missing }
            witness = LookWitness(.text)
            text = lines
        } else { witness = LookWitness(.quickLook) }
    }

    private static func fileSize(_ url: URL) throws -> Int {
        try url.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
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
        return content.hitTest(view.convert(midpoint, to: content.superview)) === canvas
    }
}

struct InspectionDrawing: NSViewRepresentable {
    let content: InspectionContent
    class Canvas: NSView {
        var content: InspectionContent?
        override func layout() {
            super.layout()
            content?.video?.frame = bounds
        }

        override func draw(_ dirtyRect: NSRect) {
            guard let content, !bounds.isEmpty else { return }
            if let image = content.picture, image.size.width > 0, image.size.height > 0 {
                let scale = min(bounds.width / image.size.width, bounds.height / image.size.height)
                let dx = (bounds.width - image.size.width * scale) * 0.5
                let dy = (bounds.height - image.size.height * scale) * 0.5
                image.draw(in: bounds.insetBy(dx: dx, dy: dy))
            } else if let text = content.text {
                (text as NSString).draw(in: bounds, withAttributes: [.font: NSFont.systemFont(ofSize: 14),
                                                                      .foregroundColor: NSColor.labelColor])
            } else { return }
            content.witness.drawn = true
        }
    }

    func makeNSView(context: Context) -> Canvas {
        let view = Canvas()
        view.content = content
        content.canvas = view
        if let video = content.video { view.wantsLayer = true; view.layer?.addSublayer(video) }
        return view
    }
    func updateNSView(_ view: Canvas, context: Context) {}
}
