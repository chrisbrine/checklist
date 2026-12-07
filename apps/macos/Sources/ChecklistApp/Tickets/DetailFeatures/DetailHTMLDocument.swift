import Foundation

enum DetailHTMLBlockKind: Equatable {
    case text, heading, quote, bullet, code, rule
}

struct DetailHTMLDocument {
    let blocks: [Block]

    struct Block {
        let kind: DetailHTMLBlockKind
        var runs: [Run] = []
    }

    struct Run {
        let text: String
        let style: DetailHTMLStyle
    }

    init?(markup: String, css: String) {
        guard markup.utf8.count <= 65_536, !markup.contains("<!"), !markup.contains("<?"),
              let rules = DetailCSSRule.parse(css) else { return nil }
        let voids = markup.replacingOccurrences(of: "<(br|hr)\\s*>", with: "<$1/>", options: .regularExpression)
        let source = voids.replacingOccurrences(of: "&nbsp;", with: "&#160;")
        let parser = XMLParser(data: Data(("<detail-root>" + source + "</detail-root>").utf8))
        parser.shouldResolveExternalEntities = false
        let sink = DetailHTMLSink(rules: rules)
        parser.delegate = sink
        guard parser.parse(), !sink.blocks.isEmpty else { return nil }
        blocks = sink.blocks
    }
}

private final class DetailHTMLSink: NSObject, XMLParserDelegate {
    private struct Frame {
        let element: DetailHTMLElement
        let style: DetailHTMLStyle
        var listItem = 0
    }

    private static let wrapper = "detail-root"
    private static let names = Set([
        "section", "div", "span", "p", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "blockquote",
        "pre", "code", "strong", "em", "b", "i", "u", "s", "br", "hr", "figure", "figcaption",
        "table", "caption", "thead", "tbody", "tfoot", "tr", "th", "td", "a",
    ])
    private static let attrs = Set(["class", "lang", "dir", "aria-label"])
    private let rules: [DetailCSSRule]
    private var frames: [Frame] = []
    private var nodeCount = 0
    private var block = DetailHTMLDocument.Block(kind: .text)
    private(set) var blocks: [DetailHTMLDocument.Block] = []

    init(rules: [DetailCSSRule]) { self.rules = rules }

    func parser(_ parser: XMLParser, didStartElement name: String, namespaceURI: String?, qualifiedName: String?,
                attributes attrs: [String: String]) {
        let name = name.lowercased()
        nodeCount += 1
        guard nodeCount <= 2_000, frames.count < 33, namespaceURI == nil,
              isAllowed(name, attrs: attrs) else { parser.abortParsing(); return }
        let element = Self.element(name, attrs: attrs)
        let style = prepareStyle(element, attrs: attrs)
        if let kind = Self.kind(name) { start(kind, style: style) }
        else if name == "br" { block.runs.append(.init(text: "\n", style: style)) }
        else if name == "td" || name == "th", !block.runs.isEmpty { add("  ·  ", style: style) }
        frames.append(Frame(element: element, style: style))
    }

    func parser(_ parser: XMLParser, didEndElement name: String, namespaceURI: String?, qualifiedName: String?) {
        let name = name.lowercased()
        guard frames.last?.element.tag == name else { parser.abortParsing(); return }
        frames.removeLast()
        if Self.kind(name) != nil || name == Self.wrapper { flush() }
    }

    func parser(_ parser: XMLParser, foundCharacters string: String) {
        guard let frame = frames.last else { return }
        add(string, style: frame.style)
    }

    func parser(_ parser: XMLParser, resolveExternalEntityName name: String, systemID: String?) -> Data? {
        parser.abortParsing()
        return nil
    }

    private func isAllowed(_ tag: String, attrs: [String: String]) -> Bool {
        if frames.isEmpty { return tag == Self.wrapper && attrs.isEmpty && nodeCount == 1 }
        guard Self.names.contains(tag) else { return false }
        return attrs.keys.allSatisfy {
            Self.attrs.contains($0) || ($0 == "href" && tag == "a") ||
                (["th", "td"].contains(tag) && ["rowspan", "colspan"].contains($0))
        }
    }

    private static func element(_ tag: String, attrs: [String: String]) -> DetailHTMLElement {
        let classes = (attrs["class"] ?? "").split(whereSeparator: \.isWhitespace).map(String.init)
        return DetailHTMLElement(tag: tag, classes: classes)
    }

    private func prepareStyle(_ element: DetailHTMLElement, attrs: [String: String]) -> DetailHTMLStyle {
        var style = frames.last?.style ?? DetailHTMLStyle()
        let ancestors = frames.map(\.element)
        style.applyElement(element.tag, attrs: attrs)
        for rule in rules where rule.selectors.contains(where: { $0.matches(element, ancestors: ancestors) }) {
            style.apply(rule.declarations)
        }
        return style
    }

    private static func kind(_ tag: String) -> DetailHTMLBlockKind? {
        switch tag {
        case "h1", "h2", "h3", "h4", "h5", "h6": .heading
        case "li": .bullet
        case "blockquote": .quote
        case "pre": .code
        case "hr": .rule
        case "section", "div", "p", "figure", "figcaption", "caption", "tr": .text
        default: nil
        }
    }

    private func start(_ kind: DetailHTMLBlockKind, style: DetailHTMLStyle) {
        flush()
        block = .init(kind: kind)
        if kind == .bullet { add(listMarker(), style: style) }
    }

    private func listMarker() -> String {
        guard let index = frames.lastIndex(where: { ["ol", "ul"].contains($0.element.tag) }),
              frames[index].element.tag == "ol" else { return "• " }
        frames[index].listItem += 1
        return "\(frames[index].listItem). "
    }

    private func flush() {
        if block.kind == .rule || block.runs.contains(where: { !$0.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }) {
            blocks.append(block)
        }
        block = .init(kind: .text)
    }

    private func add(_ text: String, style: DetailHTMLStyle) {
        if block.kind == .code { block.runs.append(.init(text: text, style: style)); return }
        let plain = text.replacingOccurrences(of: "\\s+", with: " ", options: .regularExpression)
        block.runs.append(.init(text: plain, style: style))
    }
}
