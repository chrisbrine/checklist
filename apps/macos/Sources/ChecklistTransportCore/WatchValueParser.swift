import Foundation
import os

struct JSONByteScanner {
    let bytes: UnsafeBufferPointer<UInt8>
    var index = 0
    var next: UInt8? { index < bytes.count ? bytes[index] : nil }

    mutating func skipSpace() {
        while index < bytes.count, [32, 9, 10, 13].contains(bytes[index]) { index += 1 }
    }

    mutating func take(_ byte: UInt8) -> Bool {
        guard index < bytes.count, bytes[index] == byte else { return false }
        index += 1; return true
    }

    mutating func consumeLiteral(_ expected: StaticString) throws {
        let start = index, count = expected.utf8CodeUnitCount
        guard start + count <= bytes.count else { throw ClientError.invalidResponse }
        let ok = expected.withUTF8Buffer { ref -> Bool in
            for offset in 0..<count where bytes[start + offset] != ref[offset] { return false }
            return true
        }
        guard ok else { throw ClientError.invalidResponse }
        index = start + count
    }

    /// Scans a JSON string without escapes; returns nil after rewinding to `"` if an escape is present.
    mutating func scanPlainString() throws -> Range<Int>? {
        let open = index; guard take(34) else { throw ClientError.invalidResponse }
        let start = index; var hasHighBit = false
        while index < bytes.count {
            let b = bytes[index]
            if b == 34 {
                let range = start..<index; index += 1
                if hasHighBit { try validateUTF8(range) }
                return range
            }
            if b == 92 { index = open; return nil }
            if b < 32 { throw ClientError.invalidResponse }
            if b >= 128 { hasHighBit = true }
            index += 1
        }
        throw ClientError.invalidResponse
    }

    mutating func validateString() throws { if try scanPlainString() == nil { _ = try decodeEscapedBytes() } }
    mutating func readStringBytes() throws -> [UInt8] {
        if let range = try scanPlainString() { return Array(bytes[range]) }
        return try decodeEscapedBytes()
    }
    mutating func readString() throws -> String {
        if let range = try scanPlainString() { return String(decoding: bytes[range], as: UTF8.self) }
        return String(decoding: try decodeEscapedBytes(), as: UTF8.self)
    }

    mutating func decodeEscapedBytes() throws -> [UInt8] {
        guard take(34) else { throw ClientError.invalidResponse }
        var output: [UInt8] = [], runStart = index, runHigh = false
        while index < bytes.count {
            let b = bytes[index]
            if b == 34 { try flushRun(runStart..<index, high: runHigh, into: &output); index += 1; return output }
            if b == 92 {
                try flushRun(runStart..<index, high: runHigh, into: &output); index += 1
                try decodeEscape(into: &output); runStart = index; runHigh = false; continue
            }
            if b < 32 { throw ClientError.invalidResponse }
            if b >= 128 { runHigh = true }
            index += 1
        }
        throw ClientError.invalidResponse
    }

    private func flushRun(_ range: Range<Int>, high: Bool, into output: inout [UInt8]) throws {
        guard !range.isEmpty else { return }
        if high { try validateUTF8(range) }
        output.append(contentsOf: bytes[range])
    }

    private mutating func decodeEscape(into output: inout [UInt8]) throws {
        guard let escaped = next else { throw ClientError.invalidResponse }
        index += 1
        switch escaped {
        case 34, 92, 47: output.append(escaped)
        case 98: output.append(8); case 102: output.append(12); case 110: output.append(10)
        case 114: output.append(13); case 116: output.append(9)
        case 117: try decodeUnicodeEscape(into: &output)
        default: throw ClientError.invalidResponse
        }
    }

    private mutating func decodeUnicodeEscape(into output: inout [UInt8]) throws {
        let first = try readHex4(), scalarValue: UInt32
        if (0xD800...0xDBFF).contains(first) {
            guard take(92), take(117) else { throw ClientError.invalidResponse }
            let second = try readHex4()
            guard (0xDC00...0xDFFF).contains(second) else { throw ClientError.invalidResponse }
            scalarValue = 0x10000 + ((UInt32(first) - 0xD800) << 10) + (UInt32(second) - 0xDC00)
        } else if (0xDC00...0xDFFF).contains(first) { throw ClientError.invalidResponse }
        else { scalarValue = UInt32(first) }
        guard let scalar = UnicodeScalar(scalarValue) else { throw ClientError.invalidResponse }
        output.append(contentsOf: scalar.utf8)
    }

    private mutating func readHex4() throws -> UInt16 {
        guard index + 4 <= bytes.count else { throw ClientError.invalidResponse }
        var value: UInt16 = 0
        for _ in 0..<4 { value = (value << 4) | UInt16(try Self.hexNibble(bytes[index])); index += 1 }
        return value
    }

    private static func hexNibble(_ b: UInt8) throws -> UInt8 {
        switch b {
        case 48...57: b - 48; case 65...70: b - 55; case 97...102: b - 87
        default: throw ClientError.invalidResponse
        }
    }

    private func validateUTF8(_ range: Range<Int>) throws {
        guard String(bytes: bytes[range], encoding: .utf8) != nil else { throw ClientError.invalidResponse }
    }

    mutating func scanNumber() throws -> (range: Range<Int>, isInteger: Bool) {
        let start = index; _ = take(45)
        if !take(48) { try scanDigits() }
        var isInteger = true
        if take(46) { isInteger = false; try scanDigits() }
        if take(101) || take(69) { isInteger = false; if !take(43) { _ = take(45) }; try scanDigits() }
        return (start..<index, isInteger)
    }

    private mutating func scanDigits() throws {
        let start = index
        while index < bytes.count, (48...57).contains(bytes[index]) { index += 1 }
        guard index > start else { throw ClientError.invalidResponse }
    }

    func parseInt64(_ range: Range<Int>) -> Int64? {
        guard !range.isEmpty else { return nil }
        var pos = range.lowerBound; let negative = bytes[pos] == 45; if negative { pos += 1 }
        guard pos < range.upperBound else { return nil }
        var mag: UInt64 = 0; let limit: UInt64 = negative ? UInt64(Int64.max) + 1 : UInt64(Int64.max)
        while pos < range.upperBound {
            let (shifted, o1) = mag.multipliedReportingOverflow(by: 10)
            let (sum, o2) = shifted.addingReportingOverflow(UInt64(bytes[pos] - 48))
            guard !o1, !o2, sum <= limit else { return nil }
            mag = sum; pos += 1
        }
        return !negative ? Int64(mag) : (mag == UInt64(Int64.max) + 1 ? Int64.min : -Int64(mag))
    }
}

enum WatchValueParser {
    static func parse(_ data: Data) throws -> WatchValue {
        try data.withUnsafeBytes { raw in
            var s = JSONByteScanner(bytes: raw.bindMemory(to: UInt8.self))
            let result = try parseValue(&s, depth: 0); s.skipSpace()
            guard s.next == nil else { throw ClientError.invalidResponse }
            return result
        }
    }

    static func parseEnvelope(_ data: Data) throws -> WatchValue {
        guard case .object(let root) = try parse(data), let payload = root["data"] else { throw ClientError.invalidResponse }
        return payload
    }

    private static func parseValue(_ s: inout JSONByteScanner, depth: Int) throws -> WatchValue {
        guard depth <= 64 else { throw ClientError.responseTooLarge }
        s.skipSpace(); guard let next = s.next else { throw ClientError.invalidResponse }
        switch next {
        case 123: return try parseObject(&s, depth: depth)
        case 91: return try parseArray(&s, depth: depth)
        case 34: return .string(try s.readString())
        case 116: try s.consumeLiteral("true"); return .boolean(true)
        case 102: try s.consumeLiteral("false"); return .boolean(false)
        case 110: try s.consumeLiteral("null"); return .null
        case 45, 48...57: return try parseNumber(&s)
        default: throw ClientError.invalidResponse
        }
    }

    private static func parseObject(_ s: inout JSONByteScanner, depth: Int) throws -> WatchValue {
        s.index += 1; s.skipSpace(); var fields: [String: WatchValue] = [:]
        if !s.take(125) {
            repeat {
                s.skipSpace(); let key = try s.readString(); s.skipSpace()
                guard s.take(58) else { throw ClientError.invalidResponse }
                fields[key] = try parseValue(&s, depth: depth + 1); s.skipSpace()
            } while s.take(44)
            guard s.take(125) else { throw ClientError.invalidResponse }
        }
        return .object(fields)
    }

    private static func parseArray(_ s: inout JSONByteScanner, depth: Int) throws -> WatchValue {
        s.index += 1; s.skipSpace(); var items: [WatchValue] = []
        if !s.take(93) {
            repeat { items.append(try parseValue(&s, depth: depth + 1)); s.skipSpace() } while s.take(44)
            guard s.take(93) else { throw ClientError.invalidResponse }
        }
        return .array(items)
    }

    private static func parseNumber(_ s: inout JSONByteScanner) throws -> WatchValue {
        let (range, isInteger) = try s.scanNumber()
        if isInteger, let intValue = s.parseInt64(range) { return .integer(intValue) }
        guard let d = Double(String(decoding: s.bytes[range], as: UTF8.self)), d.isFinite else { throw ClientError.invalidResponse }
        return isInteger ? .number(d) : (Int64(exactly: d).map(WatchValue.integer) ?? .number(d))
    }
}

/// Shared lock-protected ISO-8601 wire date parser avoiding per-call `ISO8601DateFormatter()` allocations.
package enum WireDate {
    private final class Formatters: @unchecked Sendable {
        let fractional = ISO8601DateFormatter(), whole = ISO8601DateFormatter()
        init() { fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]; whole.formatOptions = [.withInternetDateTime] }
    }
    private static let cache = OSAllocatedUnfairLock(initialState: Formatters())
    package static func parseISO8601(_ value: String?) -> Date? {
        guard let value, !value.isEmpty else { return nil }
        return cache.withLock { box in
            value.contains(".") ? (box.fractional.date(from: value) ?? box.whole.date(from: value))
                : (box.whole.date(from: value) ?? box.fractional.date(from: value))
        }
    }
}
