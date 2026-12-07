import Foundation

public struct PairingHandoff: Decodable, Equatable, Sendable {
    public let approvalID: String
    public let code: String

    private enum CodingKeys: String, CodingKey { case approvalID = "approval_id", code }

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.approvalID.opaqueID == rhs.approvalID.opaqueID && lhs.code == rhs.code
    }
}

public struct CommandReceipt: Sendable {
    public let id: String
    public let outcome: String
    public let operationID: String?
    public let body: Data
    public let pairingHandoff: PairingHandoff?

    public var terminal: Bool { outcome != "accepted" && outcome != "unknown" }

    struct ResultFields: Decodable {
        let command_id: String
        let command_outcome: String
        let operation_id: String?
    }

    init(reply: HTTPReply, id: String, enrollment: Bool = false, firstSend: Bool = false) throws {
        try CanonicalJSON.validate(reply.body)
        let result = try JSONDecoder().decode(ResultFields.self, from: reply.body)
        guard result.command_id.opaqueID == id.opaqueID,
              ["accepted", "succeeded", "committed", "rejected", "failed", "unknown"].contains(result.command_outcome),
              result.operation_id.map({ $0.isWireUUID }) != false,
              (result.command_outcome != "accepted" || result.operation_id != nil) else {
            throw ClientError.invalidResponse
        }
        self.id = id
        outcome = result.command_outcome
        operationID = result.operation_id
        if enrollment, var envelope = try JSONSerialization.jsonObject(with: reply.body) as? [String: Any],
           var data = envelope["data"] as? [String: Any], data.removeValue(forKey: "code") != nil {
            guard firstSend, reply.noStore, outcome == "succeeded" else { throw ClientError.invalidResponse }
            let handoff = try reply.privateData(PairingHandoff.self)
            guard handoff.approvalID.isWireUUID, Data(base64URL: handoff.code, count: 32) != nil else {
                throw ClientError.invalidResponse
            }
            pairingHandoff = handoff
            envelope["data"] = data
            body = try JSONSerialization.data(withJSONObject: envelope)
        } else {
            pairingHandoff = nil
            body = reply.body
        }
    }
}

