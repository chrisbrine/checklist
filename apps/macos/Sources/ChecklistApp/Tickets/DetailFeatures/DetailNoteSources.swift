import ChecklistTransport
import Foundation

struct DetailNoteSources: Sendable {
    private let source: Data
    private var ranges: [OpaqueID: Range<Int>] = [:]

    init(_ source: Data?) {
        self.source = source ?? Data()
        guard let source else { return }
        let json = DetailJSONSlices(bytes: source)
        guard let envelope = json.object(in: source.startIndex..<source.endIndex),
              let data = envelope["data"].flatMap(json.object),
              let messages = data["messages"].flatMap(json.array) else { return }
        for message in messages {
            if Task.isCancelled { return }
            add(message, using: json, includeRevisions: true)
        }
    }

    subscript(_ id: String?) -> String? {
        guard let id = id.opaqueID, let range = ranges[id] else { return nil }
        return String(bytes: source[range], encoding: .utf8)
    }

    private mutating func add(_ range: Range<Int>, using json: DetailJSONSlices, includeRevisions: Bool) {
        guard let fields = json.object(in: range) else { return }
        if let id = fields["id"].flatMap(json.string)?.opaqueID, let content = fields["content"] {
            ranges[id] = content
        }
        if includeRevisions, let revisions = fields["note_revisions"].flatMap(json.array) {
            for revision in revisions { add(revision, using: json, includeRevisions: false) }
        }
    }
}

/// Slices a response after the transport has validated its JSON without
/// re-encoding accepted numerical tokens. Field names alone are decoded.
private struct DetailJSONSlices {
    let bytes: Data

    func object(in range: Range<Int>) -> [String: Range<Int>]? {
        var index = range.lowerBound
        guard consume(123, at: &index, before: range.upperBound) else { return nil }
        var result: [String: Range<Int>] = [:]
        while !consume(125, at: &index, before: range.upperBound) {
            guard let (key, span) = field(at: &index, before: range.upperBound),
                  result.updateValue(span, forKey: key) == nil else { return nil }
            if !consume(44, at: &index, before: range.upperBound) {
                return consume(125, at: &index, before: range.upperBound) ? result : nil
            }
        }
        return result
    }

    func array(in range: Range<Int>) -> [Range<Int>]? {
        var index = range.lowerBound
        guard consume(91, at: &index, before: range.upperBound) else { return nil }
        var result: [Range<Int>] = []
        while !consume(93, at: &index, before: range.upperBound) {
            guard let span = value(at: &index, before: range.upperBound) else { return nil }
            result.append(span)
            if !consume(44, at: &index, before: range.upperBound) {
                return consume(93, at: &index, before: range.upperBound) ? result : nil
            }
        }
        return result
    }

    func string(_ range: Range<Int>) -> String? {
        try? JSONDecoder().decode(String.self, from: bytes[range])
    }

    private func field(at index: inout Int, before end: Int) -> (String, Range<Int>)? {
        whitespace(at: &index, before: end)
        let start = index
        guard skipString(at: &index, before: end), let key = string(start..<index),
              consume(58, at: &index, before: end), let value = value(at: &index, before: end) else { return nil }
        return (key, value)
    }

    private func value(at index: inout Int, before end: Int) -> Range<Int>? {
        whitespace(at: &index, before: end)
        let start = index
        guard index < end else { return nil }
        switch bytes[index] {
        case 34: guard skipString(at: &index, before: end) else { return nil }
        case 91, 123: guard skipContainer(at: &index, before: end) else { return nil }
        default:
            while index < end && !Self.breakAfterScalar(bytes[index]) { index += 1 }
        }
        return index > start ? start..<index : nil
    }

    private func skipContainer(at index: inout Int, before end: Int) -> Bool {
        index += 1
        var nesting = 1
        while index < end && nesting > 0 {
            switch bytes[index] {
            case 34:
                guard skipString(at: &index, before: end) else { return false }
                continue
            case 91, 123: nesting += 1
            case 93, 125: nesting -= 1
            default: break
            }
            index += 1
        }
        return nesting == 0
    }

    private func skipString(at index: inout Int, before end: Int) -> Bool {
        guard index < end, bytes[index] == 34 else { return false }
        index += 1
        while index < end {
            let byte = bytes[index]
            index += 1
            if byte == 34 { return true }
            if byte == 92 { index += 1 }
        }
        return false
    }

    private func consume(_ expected: UInt8, at index: inout Int, before end: Int) -> Bool {
        whitespace(at: &index, before: end)
        guard index < end, bytes[index] == expected else { return false }
        index += 1
        return true
    }

    private func whitespace(at index: inout Int, before end: Int) {
        while index < end && Self.white(bytes[index]) { index += 1 }
    }

    private static func white(_ byte: UInt8) -> Bool { byte == 32 || byte == 9 || byte == 10 || byte == 13 }
    private static func breakAfterScalar(_ byte: UInt8) -> Bool {
        white(byte) || byte == 44 || byte == 93 || byte == 125
    }
}
