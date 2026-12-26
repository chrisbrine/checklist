import AVFoundation
import PDFKit
import SwiftUI

struct InspectionDrawing: NSViewRepresentable {
    let content: InspectionContent

    class Picture: NSImageView {
        var content: InspectionContent?
        override func layout() {
            super.layout()
            content?.video?.frame = bounds
        }
        override func draw(_ dirtyRect: NSRect) {
            super.draw(dirtyRect)
            if image != nil && !dirtyRect.isEmpty { content?.witness.drawn = true }
        }
    }

    func makeNSView(context: Context) -> NSView {
        if content.pdf != nil || content.text != nil {
            let scroll = InspectionScroll()
            scroll.install(content)
            content.canvas = scroll
            return scroll
        }
        let view = Picture()
        view.imageScaling = .scaleProportionallyUpOrDown
        view.animates = true
        view.image = content.picture
        view.content = content
        content.canvas = view
        if let video = content.video { view.wantsLayer = true; view.layer?.addSublayer(video) }
        return view
    }
    func sizeThatFits(_ proposal: ProposedViewSize, nsView: NSView, context: Context) -> CGSize? {
        let size = proposal.replacingUnspecifiedDimensions(by: CGSize(width: 240, height: 180))
        return size.width.isFinite && size.height.isFinite ? size : nil
    }

    func updateNSView(_ view: NSView, context: Context) {}
}

private class InspectionScroll: NSScrollView {
    private let document = Document()
    func install(_ content: InspectionContent) {
        hasVerticalScroller = true
        autohidesScrollers = true
        document.content = content
        documentView = document
        drawsBackground = true
    }

    override func layout() {
        super.layout()
        document.fit(contentSize)
    }

    private class Document: NSView {
        override var isFlipped: Bool { true }
        var content: InspectionContent?
        var pages: [(PDFPage, CGRect)] = []
        let attributes: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 14), .foregroundColor: NSColor.labelColor]
        func fit(_ size: CGSize) {
            guard size.width > 0, let content else { return }
            let width = max(1, size.width - 16)
            var height: CGFloat = 8
            pages.removeAll(keepingCapacity: true)
            if let pdf = content.pdf {
                for i in 0..<pdf.pageCount {
                    guard let page = pdf.page(at: i) else { continue }
                    let box = page.bounds(for: .mediaBox)
                    let h = width * box.height / max(1, box.width)
                    pages.append((page, CGRect(x: 8, y: height, width: width, height: h)))
                    height += h + 8
                }
            } else if let text = content.text {
                let limit = CGSize(width: width, height: .greatestFiniteMagnitude)
                height += ceil((text as NSString).boundingRect(with: limit, options: [.usesLineFragmentOrigin, .usesFontLeading],
                                                                attributes: attributes).height) + 8
            }
            let fitted = CGSize(width: size.width, height: max(height, size.height))
            if frame.size != fitted { setFrameSize(fitted); needsDisplay = true }
        }

        override func draw(_ dirtyRect: NSRect) {
            guard let content, !dirtyRect.isEmpty else { return }
            if let text = content.text {
                (text as NSString).draw(with: bounds.insetBy(dx: 8, dy: 8), options: [.usesLineFragmentOrigin, .usesFontLeading],
                                        attributes: attributes)
                content.witness.drawn = true
            }
            guard let context = NSGraphicsContext.current?.cgContext else { return }
            for (page, rect) in pages where dirtyRect.intersects(rect) {
                guard let pdf = page.pageRef else { continue }
                context.saveGState()
                context.setFillColor(NSColor.white.cgColor)
                context.fill(rect)
                context.translateBy(x: 0, y: rect.minY + rect.maxY)
                context.scaleBy(x: 1, y: -1)
                context.concatenate(pdf.getDrawingTransform(.mediaBox, rect: rect, rotate: 0, preserveAspectRatio: true))
                context.drawPDFPage(pdf)
                context.restoreGState()
                content.witness.drawn = true
            }
        }
    }
}
