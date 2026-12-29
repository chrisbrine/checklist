/// Server identifiers use bytewise equality, including historically stored Unicode.
public struct OpaqueID: Hashable, Codable, Sendable {
    public let rawValue: String

    public init(_ rawValue: String) { self.rawValue = rawValue }

    public init(from decoder: any Decoder) throws {
        self.init(try decoder.singleValueContainer().decode(String.self))
    }

    public func encode(to encoder: any Encoder) throws {
        var value = encoder.singleValueContainer()
        try value.encode(rawValue)
    }

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.rawValue.utf8.elementsEqual(rhs.rawValue.utf8)
    }

    public func hash(into hasher: inout Hasher) {
        hasher.combine(rawValue.utf8.count)
        for byte in rawValue.utf8 { hasher.combine(byte) }
    }
}

public extension String {
    var opaqueID: OpaqueID { OpaqueID(self) }
}

public extension Optional where Wrapped == String {
    var opaqueID: OpaqueID? { map(OpaqueID.init) }
}
