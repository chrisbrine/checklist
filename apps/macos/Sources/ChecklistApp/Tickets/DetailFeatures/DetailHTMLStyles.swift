import Foundation

struct DetailHTMLStyle: Equatable {
    var bold = false
    var italic = false
    var code = false
    var strike = false
    var color: DetailHTMLColor?
    var alignment = Alignment.leading
    var link: URL?

    enum Alignment: String { case leading = "left", center, trailing = "right" }

    mutating func apply(_ declarations: [DetailCSSRule.Declaration]) {
        for declaration in declarations {
            switch declaration {
            case .bold(let value): bold = value
            case .italic(let value): italic = value
            case .strike(let value): strike = value
            case .color(let value): color = value
            case .alignment(let value): alignment = value
            case .inert: break
            }
        }
    }

    mutating func applyElement(_ name: String, attrs: [String: String]) {
        switch name {
        case "strong", "b", "th": bold = true
        case "em", "i", "blockquote": italic = true
        case "code", "pre": code = true
        case "s": strike = true
        case "a": link = attrs["href"].flatMap(URL.init(string:)).flatMap(Self.allowedLink)
        default: break
        }
    }

    private static func allowedLink(_ url: URL) -> URL? {
        guard url.scheme?.lowercased() == "https", url.host?.isEmpty == false,
              url.user == nil, url.password == nil else { return nil }
        return url
    }
}

struct DetailHTMLColor: Equatable {
    let rgb: UInt32
    let opacity: Double

    init?(_ hex: String) {
        guard hex.first == "#" else { return nil }
        let source = hex.dropFirst()
        let expanded = [3, 4].contains(source.count) ? source.map { String(repeating: String($0), count: 2) }.joined()
            : String(source)
        guard [6, 8].contains(expanded.count), let value = UInt32(expanded, radix: 16) else { return nil }
        rgb = expanded.count == 8 ? value >> 8 : value
        opacity = expanded.count == 8 ? Double(value & 255) / 255 : 1
    }
}

struct DetailHTMLElement {
    let tag: String
    let classes: [String]
}

/// Use native styles for the CSS properties with a direct representation.
/// Supported layout declarations stay inert, as in the legacy native adapter.
struct DetailCSSRule {
    let selectors: [Selector]
    let declarations: [Declaration]

    struct Selector {
        private let steps: [DetailHTMLElement]

        init?(_ raw: String) {
            let parts = raw.split(whereSeparator: \.isWhitespace)
            let steps = parts.compactMap(Self.step)
            guard (1...4).contains(parts.count), steps.count == parts.count else { return nil }
            self.steps = steps
        }

        private static func step(_ raw: Substring) -> DetailHTMLElement? {
            let parts = raw.split(separator: ".", maxSplits: 1, omittingEmptySubsequences: false)
            guard let tag = parts.first, parts.allSatisfy({ $0.utf8.allSatisfy(isIdentifier) }),
                  parts.last?.isEmpty == false else { return nil }
            return DetailHTMLElement(tag: tag.lowercased(), classes: parts.dropFirst().map(String.init))
        }

        private static func isIdentifier(_ byte: UInt8) -> Bool {
            (65...90).contains(byte) || (97...122).contains(byte) || (48...57).contains(byte) || byte == 45 || byte == 95
        }

        func matches(_ element: DetailHTMLElement, ancestors: [DetailHTMLElement]) -> Bool {
            guard let target = steps.last, Self.matches(target, element) else { return false }
            var remaining = steps.dropLast()
            for ancestor in ancestors.reversed() {
                guard let next = remaining.last else { break }
                if Self.matches(next, ancestor) { remaining.removeLast() }
            }
            return remaining.isEmpty
        }

        private static func matches(_ step: DetailHTMLElement, _ element: DetailHTMLElement) -> Bool {
            (step.tag.isEmpty || step.tag == element.tag) && step.classes.allSatisfy(element.classes.contains)
        }
    }

    enum Declaration {
        case bold(Bool), italic(Bool), strike(Bool), color(DetailHTMLColor?), alignment(DetailHTMLStyle.Alignment), inert

        private static let styles: [String: Self] = [
            "font-weight:bold": .bold(true), "font-weight:700": .bold(true),
            "font-weight:bolder": .bold(true), "font-weight:600": .bold(true),
            "font-weight:800": .bold(true), "font-weight:900": .bold(true),
            "font-weight:normal": .bold(false), "font-weight:400": .bold(false),
            "font-style:italic": .italic(true), "font-style:normal": .italic(false),
            "text-decoration:line-through": .strike(true), "text-decoration:none": .strike(false),
        ]

        private static let inactive = Set([
            "background-color", "font-size", "line-height", "white-space", "overflow-wrap", "border", "border-color",
            "border-style", "border-width", "padding", "margin", "width", "max-width", "display", "gap",
            "flex-direction", "flex-wrap", "align-items", "justify-content", "grid-template-columns",
            "padding-top", "padding-right", "padding-bottom", "padding-left",
            "margin-top", "margin-right", "margin-bottom", "margin-left",
        ])

        init?(_ pair: [Substring]) {
            guard pair.count == 2 else { return nil }
            let key = pair[0].trimmingCharacters(in: .whitespacesAndNewlines)
            let value = pair[1].trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            switch key {
            case "color":
                if value == "currentcolor" { self = .color(nil) }
                else if let color = DetailHTMLColor(value) { self = .color(color) }
                else { return nil }
            case "text-align":
                guard let align = Self.alignment(value) else { return nil }
                self = .alignment(align)
            default:
                guard let style = Self.basic(key, value) else { return nil }
                self = style
            }
        }

        private static func alignment(_ value: String) -> DetailHTMLStyle.Alignment? {
            switch value {
            case "start", "justify": .leading
            case "end": .trailing
            default: DetailHTMLStyle.Alignment(rawValue: value)
            }
        }

        private static func basic(_ key: String, _ value: String) -> Self? {
            if let style = styles[key + ":" + value] { return style }
            guard inactive.contains(key), !value.isEmpty, !value.contains("url("),
                  !value.contains("@"), !value.contains("var(") else { return nil }
            return .inert
        }
    }

    static func parse(_ css: String) -> [Self]? {
        let source = css.trimmingCharacters(in: .whitespacesAndNewlines)
        if source.isEmpty { return [] }
        let pieces = source.split(separator: "}", omittingEmptySubsequences: false)
        guard source.utf8.count <= 16_384, source.hasSuffix("}"), (2...129).contains(pieces.count) else { return nil }
        let rules = pieces.dropLast().compactMap(Self.rule)
        return rules.count == pieces.count - 1 ? rules : nil
    }

    private static func rule(_ input: Substring) -> Self? {
        let parts = input.split(separator: "{", omittingEmptySubsequences: false)
        guard parts.count == 2 else { return nil }
        let targets = parts[0].split(separator: ",", omittingEmptySubsequences: false)
        let selectors = targets.compactMap { Selector(String($0)) }
        guard !selectors.isEmpty, selectors.count == targets.count else { return nil }
        let entries = parts[1].split(separator: ";").filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        let declarations = entries.compactMap { Declaration($0.split(separator: ":", omittingEmptySubsequences: false)) }
        guard !declarations.isEmpty, declarations.count == entries.count else { return nil }
        return Self(selectors: selectors, declarations: declarations)
    }
}
