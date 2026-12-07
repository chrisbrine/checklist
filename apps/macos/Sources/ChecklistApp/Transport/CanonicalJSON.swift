import CryptoKit
import Foundation
import JavaScriptCore

// JSONDecoder accepts duplicate members. Signed inputs must reject them before any typed decoding.
// Use ECMAScript's number renderer for JCS and sort object member names by UTF-16 code units.
package enum CanonicalJSON {
    static func validate(_ json: Data) throws {
        var parser = Parser(bytes: Array(json), canonical: false)
        _ = try parser.document()
    }

    package static func encode(_ json: Data) throws -> Data {
        var parser = Parser(bytes: Array(json), canonical: true)
        return Data(try parser.document())
    }

    private struct Parser {
        let bytes: [UInt8]
        let canonical: Bool
        var index = 0
        var javascript: JSContext?
        var next: UInt8? { index < bytes.count ? bytes[index] : nil }

        mutating func document() throws -> [UInt8] {
            let output = try value(depth: 0)
            skipSpace()
            guard next == nil else { throw ClientError.invalidResponse }
            return output
        }

        mutating func value(depth: Int) throws -> [UInt8] {
            guard depth <= 64 else { throw ClientError.responseTooLarge }
            skipSpace()
            guard let next else { throw ClientError.invalidResponse }
            switch next {
            case 123: return try object(depth: depth)
            case 91: return try array(depth: depth)
            case 34: return try string().encoded
            case 116: return try literal("true")
            case 102: return try literal("false")
            case 110: return try literal("null")
            case 45, 48...57: return try number()
            default: throw ClientError.invalidResponse
            }
        }

        mutating func object(depth: Int) throws -> [UInt8] {
            index += 1
            skipSpace()
            var keys = Set<[UInt16]>()
            var members: [(key: [UInt16], encoded: [UInt8])] = []
            if !take(125) {
                repeat {
                    skipSpace()
                    let (name, wire) = try string()
                    let key = Array(name.utf16)
                    guard keys.insert(key).inserted else { throw ClientError.invalidResponse }
                    skipSpace()
                    guard take(58) else { throw ClientError.invalidResponse }
                    let child = try value(depth: depth + 1)
                    if canonical { members.append((key, wire + [58] + child)) }
                    skipSpace()
                } while take(44)
                guard take(125) else { throw ClientError.invalidResponse }
            }
            return canonical
                ? [123] + members.sorted { $0.key.lexicographicallyPrecedes($1.key) }.map(\.encoded).joined(separator: [44]) + [125]
                : []
        }

        mutating func array(depth: Int) throws -> [UInt8] {
            index += 1
            skipSpace()
            var children: [[UInt8]] = []
            if !take(93) {
                repeat {
                    let child = try value(depth: depth + 1)
                    if canonical { children.append(child) }
                    skipSpace()
                } while take(44)
                guard take(93) else { throw ClientError.invalidResponse }
            }
            return canonical ? [91] + children.joined(separator: [44]) + [93] : []
        }

        mutating func string() throws -> (name: String, encoded: [UInt8]) {
            let start = index
            guard take(34) else { throw ClientError.invalidResponse }
            while let byte = next, byte != 34 {
                if take(92), next == nil { throw ClientError.invalidResponse }
                index += 1
            }
            guard take(34), let name = try? JSONDecoder().decode(String.self, from: Data(bytes[start..<index])) else {
                throw ClientError.invalidResponse
            }
            if !canonical { return (name, []) }
            var output: [UInt8] = [34]
            let digits = Array("0123456789abcdef".utf8)
            for byte in name.utf8 {
                switch byte {
                case 8: output += [92, 98]
                case 9: output += [92, 116]
                case 10: output += [92, 110]
                case 12: output += [92, 102]
                case 13: output += [92, 114]
                case 34, 92: output += [92, byte]
                case 0...31: output += [92, 117, 48, 48, digits[Int(byte >> 4)], digits[Int(byte & 15)]]
                default: output.append(byte)
                }
            }
            output.append(34)
            return (name, output)
        }

        mutating func number() throws -> [UInt8] {
            let start = index
            _ = take(45)
            if !take(48) { try digits() }
            if take(46) { try digits() }
            if take(101) || take(69) {
                if !take(43) { _ = take(45) }
                try digits()
            }
            let text = String(decoding: bytes[start..<index], as: UTF8.self)
            guard let number = Double(text), number.isFinite else { throw ClientError.invalidResponse }
            if !canonical { return [] }
            if javascript == nil { javascript = JSContext() }
            guard let rendered = javascript?.objectForKeyedSubscript("JSON")
                .invokeMethod("stringify", withArguments: [number]).toString() else {
                throw ClientError.invalidResponse
            }
            return Array(rendered.utf8)
        }

        mutating func digits() throws {
            let start = index
            while let byte = next, (48...57).contains(byte) { index += 1 }
            guard index > start else { throw ClientError.invalidResponse }
        }

        mutating func literal(_ text: String) throws -> [UInt8] {
            for byte in text.utf8 where !take(byte) { throw ClientError.invalidResponse }
            return canonical ? Array(text.utf8) : []
        }

        mutating func skipSpace() {
            while let byte = next, byte == 32 || byte == 9 || byte == 10 || byte == 13 { index += 1 }
        }

        mutating func take(_ byte: UInt8) -> Bool {
            guard next == byte else { return false }
            index += 1
            return true
        }
    }
}

extension Sequence where Element == UInt8 {
    var lowerHex: String { map { String(format: "%02x", $0) }.joined() }
}

extension Data {
    var base64URL: String {
        base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }

    init?(base64URL: String, count: Int) {
        let wire = base64URL.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let padding = String(repeating: "=", count: (4 - wire.utf8.count % 4) % 4)
        guard let bytes = Data(base64Encoded: wire + padding), bytes.count == count, bytes.base64URL == base64URL else {
            return nil
        }
        self = bytes
    }

    package var sha256: String { SHA256.hash(data: self).lowerHex }
}
