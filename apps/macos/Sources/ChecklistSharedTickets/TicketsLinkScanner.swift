import ChecklistTicketIntents
import Foundation

/// Host-side link extractor following `Tests/Shared/links.json`.
/// Only `https` addresses without userinfo, control characters, or bidi marks earn a handle.
package enum TicketsLinkScanner {
    private static let trailingPunctuation = Set<Character>([".", ",", ";", ":", "!", "?"])

    /// Extracts ordered, deduplicated verified HTTPS links from delivered plain or Markdown text.
    package static func scan(_ text: String) -> [VerifiedLink] {
        guard text.localizedCaseInsensitiveContains("https://") else { return [] }
        var found: [VerifiedLink] = []
        var seen = Set<String>()
        var cursor = text.startIndex
        while cursor < text.endIndex {
            guard let range = text.range(of: "https://", options: .caseInsensitive, range: cursor..<text.endIndex) else {
                break
            }
            if isBoundaryBefore(range.lowerBound, in: text) {
                let raw = extractCandidate(from: range.lowerBound, in: text)
                if let link = verified(raw), seen.insert(link.url.absoluteString).inserted {
                    found.append(link)
                }
                cursor = text.index(range.lowerBound, offsetBy: max(1, raw.count), limitedBy: text.endIndex) ?? text.endIndex
            } else {
                cursor = range.upperBound
            }
        }
        return found
    }

    private static func isBoundaryBefore(_ index: String.Index, in text: String) -> Bool {
        guard index > text.startIndex else { return true }
        let previous = text[text.index(before: index)]
        return !previous.isLetter && !previous.isNumber && previous != "+" && previous != "-" && previous != "."
    }

    private static func extractCandidate(from start: String.Index, in text: String) -> String {
        var end = start
        while end < text.endIndex {
            let char = text[end]
            if isDelimiter(char) { break }
            end = text.index(after: end)
        }
        return trimTrailing(String(text[start..<end]))
    }

    private static func isDelimiter(_ char: Character) -> Bool {
        if char.isWhitespace || char.isNewline { return true }
        if ["<", ">", "\"", "'", "`"].contains(char) { return true }
        return char.unicodeScalars.contains { $0.properties.generalCategory == .control }
    }

    private static func trimTrailing(_ raw: String) -> String {
        var text = raw
        while let last = text.last {
            if trailingPunctuation.contains(last) {
                text.removeLast()
            } else if isUnmatchedCloser(last, in: text) {
                text.removeLast()
            } else {
                break
            }
        }
        return text
    }

    private static func isUnmatchedCloser(_ char: Character, in text: String) -> Bool {
        let opener: Character
        switch char {
        case ")": opener = "("
        case "]": opener = "["
        case "}": opener = "{"
        default: return false
        }
        let opens = text.count { $0 == opener }
        let closes = text.count { $0 == char }
        return closes > opens
    }

    private static func verified(_ raw: String) -> VerifiedLink? {
        guard raw.utf8.count <= 2_048,
              let range = raw.range(of: "://"),
              range.lowerBound != raw.startIndex else { return nil }
        let normalized = "https" + raw[range.lowerBound...]
        guard let url = URL(string: normalized), let link = VerifiedLink(url) else { return nil }
        return link
    }
}
