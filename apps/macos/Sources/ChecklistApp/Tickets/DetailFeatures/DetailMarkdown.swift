import ChecklistStyle
import SwiftUI

struct DetailMarkdown: View {
    let text: String
    let role: TextRole

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            ForEach(Array(DetailMarkdownBlock.parse(text).enumerated()), id: \.offset) { _, block in
                styled(block)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private func styled(_ block: DetailMarkdownBlock) -> some View {
        switch block {
        case .title(let text):
            DetailInline(text: text, role: .sectionTitle).accessibilityAddTraits(.isHeader)
        case .quote(let text):
            DetailInline(text: text, role: role).italic().padding(.leading, Spacing.control)
                .foregroundStyle(Color.checklistSecondaryText)
        case .list(let text):
            DetailInline(text: text, role: role).padding(.leading, Spacing.small)
        case .code(let language, let source):
            VStack(alignment: .leading, spacing: Spacing.tight) {
                if !language.isEmpty { Text(verbatim: language).checklistFont(.captionEmphasis) }
                ScrollView(.horizontal) { Text(verbatim: source).checklistFont(.codeCallout).textSelection(.enabled) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .checklistCard(padding: Spacing.small)
        case .paragraph(let text):
            DetailInline(text: text, role: role)
        }
    }
}

struct DetailInline: View {
    let text: String
    let role: TextRole

    var body: some View {
        Text(Self.rendered(text)).checklistFont(role)
            .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            .environment(\.openURL, OpenURLAction { url in
                Self.allowed(url) ? .systemAction : .discarded
            })
    }

    static func rendered(_ text: String) -> AttributedString {
        guard !text.contains("<"), !text.contains("![") else { return AttributedString(text) }
        let options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        return (try? AttributedString(markdown: text, options: options)) ?? AttributedString(text)
    }

    static func allowed(_ url: URL) -> Bool {
        url.scheme?.lowercased() == "https" && url.host?.isEmpty == false && url.user == nil && url.password == nil
    }
}

enum DetailMarkdownBlock: Equatable {
    case title(String), quote(String), list(String), code(String, String), paragraph(String)

    static func parse(_ text: String) -> [Self] {
        var scanner = Scanner()
        for line in text.components(separatedBy: "\n") { scanner.feed(line) }
        scanner.finish()
        return scanner.blocks
    }
}

private extension DetailMarkdownBlock {
    struct Scanner {
        var blocks: [DetailMarkdownBlock] = []
        var lines: [String] = []
        var fence: (mark: String, language: String)?

        mutating func feed(_ line: String) {
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if let fence {
                if isClose(trimmed, mark: fence.mark) { endCode(fence.language) }
                else { lines.append(line) }
                return
            }
            if let opening = openFence(trimmed) {
                flush()
                fence = opening
            } else if let block = specialLine(trimmed) {
                flush()
                blocks.append(block)
            } else if trimmed.isEmpty {
                flush()
            } else { lines.append(line) }
        }

        func specialLine(_ line: String) -> DetailMarkdownBlock? {
            let hashes = line.prefix { $0 == "#" }
            if (1...6).contains(hashes.count), line.dropFirst(hashes.count).first == " " {
                return .title(String(line.dropFirst(hashes.count + 1)))
            }
            if line.hasPrefix("> ") { return .quote(String(line.dropFirst(2))) }
            if ["- ", "* ", "+ "].contains(where: line.hasPrefix) { return .list("• " + line.dropFirst(2)) }
            let digits = line.prefix { ("0"..."9").contains($0) }
            if !digits.isEmpty && line.dropFirst(digits.count).hasPrefix(". ") { return .list(line) }
            return nil
        }

        func openFence(_ line: String) -> (mark: String, language: String)? {
            guard let first = line.first, first == "`" || first == "~" else { return nil }
            let mark = line.prefix { $0 == first }
            guard mark.count >= 3 else { return nil }
            return (String(mark), line.dropFirst(mark.count).trimmingCharacters(in: .whitespaces))
        }

        func isClose(_ line: String, mark: String) -> Bool {
            guard let first = mark.first else { return false }
            return line.count >= mark.count && line.allSatisfy { $0 == first }
        }

        mutating func flush() {
            guard !lines.isEmpty else { return }
            blocks.append(.paragraph(lines.joined(separator: "\n")))
            lines = []
        }

        mutating func endCode(_ language: String) {
            blocks.append(.code(language, lines.joined(separator: "\n")))
            lines = []
            fence = nil
        }

        mutating func finish() {
            if let fence { endCode(fence.language) }
            else { flush() }
        }
    }
}
