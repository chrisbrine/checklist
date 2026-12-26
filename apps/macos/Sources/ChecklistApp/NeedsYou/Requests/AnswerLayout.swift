import AppKit
import SwiftUI

struct AnswerLayout: Equatable {
    let width, height, scale, row: CGFloat
    let columns: Int
    let opener, scroll: Bool
    let more: String?
    let labels: [String]
    let footer, viewport: CGFloat

    @MainActor init(_ scene: AnswerScene, size: CGSize, scale: CGFloat, open: Bool, draft: RequestDraft) {
        let available = max(100, size.width - 42)
        self.width = available
        self.scale = scale
        let titles = scene.options.enumerated().map { index, option in
            scene.form.short?.type == "choice" ? "\(index + 1) " + option.title.quotedOption : option.title
        }
        labels = titles
        let font = NSFont.systemFont(ofSize: 13 * scale, weight: .medium)
        let longest = titles.map { ($0 as NSString).size(withAttributes: [.font: font]).width }.max() ?? 0
        let count = min(max(titles.count, 1), max(1, Int((available + 6) / (longest + 30))))
        columns = count
        let column = floor((available + 6) / CGFloat(count)) - 6
        let labelHeight = Self.measure(titles, column - 18, font).max() ?? 0
        let button = max(28, ceil(font.ascender - font.descender) + 11)
        row = max(button, labelHeight + 10)
        footer = button
        let options = scene.look == nil && scene.state == nil ? titles.count : 0
        let grid = ceil(CGFloat(options) / CGFloat(count)) * (row + 6)
        let metrics = Self.measureText(scene, draft, available, font)
        let content = scene.measured ?? metrics.reduce(0) { $0 + $1.height }
        // Leave the bottom bezel inside AppKit's integral clip bounds at both display scales.
        let reserved = button * 2 + 32
        let low = floor(size.height * 0.4)
        let ideal = content + grid + reserved
        opener = !open && ideal > low && scene.state == nil && scene.look == nil
        let visible = reserved + content + (opener ? 0 : grid)
        height = open ? size.height : min(low, max(visible, reserved + 24))
        viewport = height - reserved + 6
        scroll = visible > height
        let room = height - reserved
        more = content <= room ? nil : metrics.first(where: { $0.height > room })?.name
            ?? (scene.statement?.lines.isEmpty == false ? "More answer text" : "More question text")
    }

    private static func measure(_ lines: [String], _ width: CGFloat, _ font: NSFont) -> [CGFloat] {
        let limit = NSSize(width: max(1, width), height: .greatestFiniteMagnitude)
        return lines.map {
            ceil(($0 as NSString).boundingRect(with: limit, options: [.usesLineFragmentOrigin, .usesFontLeading],
                                               attributes: [.font: font]).height)
        }
    }

    private struct Part { let name: String; let height: CGFloat }

    @MainActor private static func measureText(_ scene: AnswerScene, _ draft: RequestDraft,
                                               _ width: CGFloat, _ font: NSFont) -> [Part] {
        func part(_ title: String, _ lines: [String], _ extra: CGFloat = 0) -> Part {
            let heights = measure(lines, width, font)
            return Part(name: title, height: heights.reduce(extra) { $0 + $1 + 6 })
        }
        var prompts = [scene.form.heading, scene.form.subtitle, scene.state ?? scene.feedback].compactMap { $0 }
        prompts += scene.form.commands.flatMap { [$0["text"].string, $0["working_directory"].string, "Copy command"].compactMap { $0 } }
        var result = [part("More question text", prompts)]
        if scene.text, let key = scene.form.short?.id.opaqueID {
            result.append(part("More answer text", [draft.text[key] ?? "Your answer"], 18))
        }
        if scene.note || scene.mode.field(scene.requester) != nil {
            result.append(part("More note text", [draft.explanation], font.pointSize * 2 + 12))
        }
        if let statement = scene.statement, !scene.shownLines.isEmpty {
            result.append(part("More answer text", scene.shownLines + [statement.effect], 12))
        }
        return result
    }
}

struct StripBounds: NSViewRepresentable {
    @Binding var size: CGSize

    class Probe: NSView {
        var report: ((CGSize) -> Void)?
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            NotificationCenter.default.removeObserver(self)
            if let window {
                NotificationCenter.default.addObserver(self, selector: #selector(update),
                                                       name: NSWindow.didResizeNotification, object: window)
            }
            update()
        }
        override func setFrameSize(_ newSize: NSSize) {
            super.setFrameSize(newSize)
            update()
        }
        @objc func update() {
            guard let window, bounds.width > 0 else { return }
            let size = CGSize(width: bounds.width, height: window.contentLayoutRect.height)
            DispatchQueue.main.async { [weak self] in self?.report?(size) }
        }
    }

    func makeNSView(context: Context) -> Probe {
        let probe = Probe()
        probe.report = { if size != $0 { size = $0 } }
        return probe
    }
    func updateNSView(_ view: Probe, context: Context) {}
}
