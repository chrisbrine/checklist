import Foundation

public struct BridgeReply: Sendable, Equatable {
    public let status: Int
    public let contentType: String?
    public let body: String?

    public init(status: Int, contentType: String? = nil, body: String? = nil) {
        self.status = status
        self.contentType = contentType
        self.body = body
    }

    public static func json(_ body: String, status: Int = 200) -> Self {
        Self(status: status, contentType: "application/json", body: body)
    }

    /// A refusal in the gateway's `{"error":{"code":…}}` form, so the page's refusal rules apply unchanged.
    public static func refusal(_ status: Int, code: String?) -> Self {
        guard let code, (1...64).contains(code.utf8.count), code.utf8.allSatisfy({ (65...90).contains($0) || $0 == 95 }) else {
            return Self(status: status)
        }
        return .json(#"{"error":{"code":"\#(code)"}}"#, status: status)
    }
}
struct BridgeHTTPFailure: Error {
    let reply: BridgeReply

    init(status: Int, code: String?) { reply = .refusal(status, code: code) }
}
