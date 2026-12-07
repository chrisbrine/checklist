import ChecklistStyle
import SwiftUI

struct DetailHTML: View {
    let document: DetailHTMLDocument

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            ForEach(Array(document.blocks.enumerated()), id: \.offset) { _, block in row(block) }
        }
        .environment(\.openURL, OpenURLAction { url in DetailInline.allowed(url) ? .systemAction : .discarded })
    }

    @ViewBuilder private func row(_ block: DetailHTMLDocument.Block) -> some View {
        switch block.kind {
        case .rule: Divider()
        case .heading: text(block, role: .sectionTitle).accessibilityAddTraits(.isHeader)
        case .code:
            ScrollView(.horizontal) { text(block, role: .codeCallout) }
                .checklistCard(padding: Spacing.small)
        case .bullet, .quote: text(block, role: .callout).padding(.leading, Spacing.small)
        case .text: text(block, role: .callout)
        }
    }

    private func text(_ block: DetailHTMLDocument.Block, role: TextRole) -> some View {
        let alignment = block.runs.first?.style.alignment ?? .leading
        let align: TextAlignment = switch alignment {
        case .leading: .leading
        case .center: .center
        case .trailing: .trailing
        }
        return Text(attributed(block.runs)).checklistFont(role).textSelection(.enabled)
            .multilineTextAlignment(align)
            .frame(maxWidth: .infinity, alignment: align == .center ? .center : align == .trailing ? .trailing : .leading)
    }

    private func attributed(_ runs: [DetailHTMLDocument.Run]) -> AttributedString {
        runs.reduce(into: AttributedString()) { result, run in
            var text = AttributedString(run.text)
            let style = run.style
            var intent: InlinePresentationIntent = []
            if style.bold { intent.insert(.stronglyEmphasized) }
            if style.italic { intent.insert(.emphasized) }
            if style.code { intent.insert(.code) }
            if style.strike { intent.insert(.strikethrough) }
            text.inlinePresentationIntent = intent
            text.link = style.link
            if let color = style.color { text.foregroundColor = Self.color(color) }
            result.append(text)
        }
    }

    private static func color(_ color: DetailHTMLColor) -> Color {
        let value = color.rgb
        return Color(red: Double((value >> 16) & 255) / 255, green: Double((value >> 8) & 255) / 255,
                     blue: Double(value & 255) / 255, opacity: color.opacity)
    }
}
