import CryptoKit
import Foundation
import JavaScriptCore
import os

// JSONDecoder accepts duplicate members. Signed inputs must reject them before any typed decoding.
// Use ECMAScript's number renderer for JCS and sort object member names by UTF-16 code units.
package enum CanonicalJSON {
    private static let maxSafeInteger: Int64 = 9_007_199_254_740_991
    private static let hexDigits: [UInt8] = Array("0123456789abcdef".utf8)
    private static let numberFormatter = SharedNumberFormatter()

    package static func validate(_ json: Data) throws {
        try json.withUnsafeBytes { raw in
            var parser = Parser(scanner: JSONByteScanner(bytes: raw.bindMemory(to: UInt8.self)), canonical: false)
            _ = try parser.document()
        }
    }

    package static func encode(_ json: Data) throws -> Data {
        try json.withUnsafeBytes { raw in
            var parser = Parser(scanner: JSONByteScanner(bytes: raw.bindMemory(to: UInt8.self)), canonical: true)
            return Data(try parser.document())
        }
    }

    private final class SharedNumberFormatter: @unchecked Sendable {
        private let lock = OSAllocatedUnfairLock()
        private var context: JSContext?, jsonObject: JSValue?

        func stringify(_ number: Double) throws -> [UInt8] {
            try lock.withLock {
                if context == nil { context = JSContext(); jsonObject = context?.objectForKeyedSubscript("JSON") }
                guard let rendered = jsonObject?.invokeMethod("stringify", withArguments: [number])?.toString() else {
                    throw ClientError.invalidResponse
                }
                return Array(rendered.utf8)
            }
        }
    }

    private struct Parser {
        var scanner: JSONByteScanner
        let canonical: Bool

        mutating func document() throws -> [UInt8] {
            let output = try value(depth: 0); scanner.skipSpace()
            guard scanner.next == nil else { throw ClientError.invalidResponse }
            return output
        }

        mutating func value(depth: Int) throws -> [UInt8] {
            guard depth <= 64 else { throw ClientError.responseTooLarge }
            scanner.skipSpace(); guard let next = scanner.next else { throw ClientError.invalidResponse }
            switch next {
            case 123: return try object(depth: depth)
            case 91: return try array(depth: depth)
            case 34: return try stringValue()
            case 116: return try literal("true", bytes: [116, 114, 117, 101])
            case 102: return try literal("false", bytes: [102, 97, 108, 115, 101])
            case 110: return try literal("null", bytes: [110, 117, 108, 108])
            case 45, 48...57: return try number()
            default: throw ClientError.invalidResponse
            }
        }

        private mutating func literal(_ text: StaticString, bytes: [UInt8]) throws -> [UInt8] {
            try scanner.consumeLiteral(text); return canonical ? bytes : []
        }

        mutating func object(depth: Int) throws -> [UInt8] {
            scanner.index += 1; scanner.skipSpace()
            if scanner.take(125) { return canonical ? [123, 125] : [] }
            return canonical ? try canonicalObject(depth: depth) : try validateObject(depth: depth)
        }

        private mutating func validateObject(depth: Int) throws -> [UInt8] {
            var keys = Set<[UInt8]>()
            repeat {
                scanner.skipSpace()
                guard keys.insert(try scanner.readStringBytes()).inserted else { throw ClientError.invalidResponse }
                scanner.skipSpace(); guard scanner.take(58) else { throw ClientError.invalidResponse }
                _ = try value(depth: depth + 1); scanner.skipSpace()
            } while scanner.take(44)
            guard scanner.take(125) else { throw ClientError.invalidResponse }
            return []
        }

        private mutating func canonicalObject(depth: Int) throws -> [UInt8] {
            var keys = Set<[UInt16]>(), members: [(key: [UInt16], encoded: [UInt8])] = []
            repeat {
                scanner.skipSpace()
                let (key, wire) = try canonicalStringKey()
                guard keys.insert(key).inserted else { throw ClientError.invalidResponse }
                scanner.skipSpace(); guard scanner.take(58) else { throw ClientError.invalidResponse }
                var pair = wire; pair.append(58); pair.append(contentsOf: try value(depth: depth + 1))
                members.append((key, pair)); scanner.skipSpace()
            } while scanner.take(44)
            guard scanner.take(125) else { throw ClientError.invalidResponse }
            members.sort { $0.key.lexicographicallyPrecedes($1.key) }
            var output: [UInt8] = [123]
            for (offset, member) in members.enumerated() { if offset > 0 { output.append(44) }; output.append(contentsOf: member.encoded) }
            output.append(125); return output
        }

        mutating func array(depth: Int) throws -> [UInt8] {
            scanner.index += 1; scanner.skipSpace()
            if scanner.take(93) { return canonical ? [91, 93] : [] }
            var output: [UInt8] = canonical ? [91] : [], first = true
            repeat {
                let child = try value(depth: depth + 1)
                if canonical { if !first { output.append(44) }; output.append(contentsOf: child); first = false }
                scanner.skipSpace()
            } while scanner.take(44)
            guard scanner.take(93) else { throw ClientError.invalidResponse }
            if canonical { output.append(93) }; return output
        }

        private mutating func stringValue() throws -> [UInt8] {
            if !canonical { try scanner.validateString(); return [] }
            if let range = try scanner.scanPlainString() { return Self.wrapPlainBytes(scanner.bytes[range]) }
            return Self.encodeCanonicalString(try scanner.decodeEscapedBytes())
        }

        private mutating func canonicalStringKey() throws -> (key: [UInt16], encoded: [UInt8]) {
            if let range = try scanner.scanPlainString() {
                return (Array(String(decoding: scanner.bytes[range], as: UTF8.self).utf16), Self.wrapPlainBytes(scanner.bytes[range]))
            }
            let raw = try scanner.decodeEscapedBytes()
            return (Array(String(decoding: raw, as: UTF8.self).utf16), Self.encodeCanonicalString(raw))
        }

        private static func wrapPlainBytes(_ slice: UnsafeBufferPointer<UInt8>.SubSequence) -> [UInt8] {
            var output: [UInt8] = []; output.reserveCapacity(slice.count + 2)
            output.append(34); output.append(contentsOf: slice); output.append(34); return output
        }

        private static func encodeCanonicalString(_ utf8: [UInt8]) -> [UInt8] {
            var output: [UInt8] = []; output.reserveCapacity(utf8.count + 2); output.append(34)
            for byte in utf8 {
                switch byte {
                case 8: output += [92, 98]; case 9: output += [92, 116]; case 10: output += [92, 110]
                case 12: output += [92, 102]; case 13: output += [92, 114]; case 34, 92: output += [92, byte]
                case 0...31: output += [92, 117, 48, 48, CanonicalJSON.hexDigits[Int(byte >> 4)], CanonicalJSON.hexDigits[Int(byte & 15)]]
                default: output.append(byte)
                }
            }
            output.append(34); return output
        }

        mutating func number() throws -> [UInt8] {
            let (range, isInteger) = try scanner.scanNumber()
            if isInteger, range.count <= 16, let intValue = scanner.parseInt64(range),
               intValue >= -CanonicalJSON.maxSafeInteger && intValue <= CanonicalJSON.maxSafeInteger {
                return !canonical ? [] : (intValue == 0 ? [48] : Array(String(intValue).utf8))
            }
            guard let number = Double(String(decoding: scanner.bytes[range], as: UTF8.self)), number.isFinite else { throw ClientError.invalidResponse }
            guard canonical else { return [] }
            return number == 0 ? [48] : try CanonicalJSON.numberFormatter.stringify(number)
        }
    }
}

private let lowerHexTable: [UInt8] = Array("0123456789abcdef".utf8)

extension Sequence where Element == UInt8 {
    package var lowerHex: String {
        var bytes: [UInt8] = []; bytes.reserveCapacity(underestimatedCount * 2)
        for byte in self { bytes.append(lowerHexTable[Int(byte >> 4)]); bytes.append(lowerHexTable[Int(byte & 15)]) }
        return String(decoding: bytes, as: UTF8.self)
    }
}

extension Data {
    package var base64URL: String {
        base64EncodedString().replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }

    package init?(base64URL: String, count: Int) {
        let wire = base64URL.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let padding = String(repeating: "=", count: (4 - wire.utf8.count % 4) % 4)
        guard let bytes = Data(base64Encoded: wire + padding), bytes.count == count, bytes.base64URL == base64URL else { return nil }
        self = bytes
    }

    package var sha256: String { SHA256.hash(data: self).lowerHex }
}

extension String {
    package var isSHA256Hex: Bool { utf8.count == 64 && utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) } }
}
