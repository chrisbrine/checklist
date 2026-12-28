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
    public let id: String, outcome: String, operationID: String?, statusCode: Int
    public let body: Data
    public let pairingHandoff: PairingHandoff?

    public var terminal: Bool { outcome != "accepted" && outcome != "unknown" }

    // A retained rejection names the original command. A denial of access to the lookup does not.
    static func revocationRejection(_ reply: HTTPReply, for command: Journal.Command) -> Self? {
        guard command.intent.method == MachineRevocation.method, command.feature != nil,
              reply.isAuthoritative(403, "FORBIDDEN") || reply.isAuthoritative(404, "NOT_FOUND"),
              let receipt = try? Self(reply: reply, id: command.admission.command_id),
              receipt.outcome == "rejected", receipt.operationID == nil else { return nil }
        return receipt
    }

    struct ResultFields: Decodable {
        let command_id: String, command_outcome: String, operation_id: String?
    }

    package init(reply: HTTPReply, id: String, enrollment: Bool = false, firstSend: Bool = false) throws {
        try CanonicalJSON.validate(reply.body)
        let result = try JSONDecoder().decode(ResultFields.self, from: reply.body)
        guard result.command_id.opaqueID == id.opaqueID,
              ["accepted", "succeeded", "committed", "rejected", "failed", "unknown"].contains(result.command_outcome),
              result.operation_id.map({ $0.isWireUUID }) != false,
              (result.command_outcome != "accepted" || result.operation_id != nil) else { throw ClientError.invalidResponse }
        self.id = id; outcome = result.command_outcome
        operationID = result.operation_id; statusCode = reply.response.statusCode
        if enrollment, var envelope = try JSONSerialization.jsonObject(with: reply.body) as? [String: Any],
           var data = envelope["data"] as? [String: Any], data.removeValue(forKey: "code") != nil {
            guard firstSend, reply.noStore, outcome == "succeeded" else { throw ClientError.invalidResponse }
            let handoff = try reply.privateData(PairingHandoff.self)
            guard handoff.approvalID.isWireUUID, Data(base64URL: handoff.code, count: 32) != nil else { throw ClientError.invalidResponse }
            pairingHandoff = handoff
            envelope["data"] = data
            body = try JSONSerialization.data(withJSONObject: envelope)
        } else {
            pairingHandoff = nil
            body = reply.body
        }
    }
}

extension ChecklistClient {
    package func fetchCommandReply(_ id: String, fenceAuth: Bool = false) async throws -> HTTPReply {
        let (bearer, stamp) = (try token(), authorityStamp)
        guard binding?.scope != nil, id.isWireUUID else { throw binding?.scope == nil ? ClientError.pairingRequired : .invalidRequest }
        let reply = try await http.exchange(http.request("GET", ["v1", "commands", id], token: bearer))
        try checkStamp(stamp)
        if fenceAuth && (reply.response.statusCode == 401 || (reply.response.statusCode == 403 && (try? CommandReceipt(reply: reply, id: id)) == nil)) { noteRefusal(reply.response.statusCode, project: nil); throw ClientError.revoked }
        return reply
    }

    func receiptUnavailable(_ reply: HTTPReply, record: Journal.Command, stamp: UUID, firstSend: Bool) async -> ClientError {
        let id = record.admission.command_id
        let unknown = ClientError.outcomeUnknown(id)
        let refusal = ClientError.refused(status: reply.response.statusCode, code: reply.refusalCode)
        let optionalRoutes = ["media_type_adopt_starter", "media_round_finish", MachineRevocation.method,
                              "connection_allow", "connection_revoke", "backup_attention_dismiss", "storage_missing_settle",
                              "backup_incomplete_preview", "backup_incomplete_retire", "work_claim_recover", "work_recover"]
        let administration = MachineAdministration.Kind.allCases.contains { $0.method == record.intent.method }
        let absentRoute = refusal.isUnavailableProjection && (administration || optionalRoutes.contains(record.intent.method))
        let definiteRefusal = administration && reply.noStore && ["INVALID_INPUT", "FORBIDDEN", "CONFLICT"].contains(reply.refusalCode ?? "")
        guard firstSend, absentRoute || definiteRefusal else { return unknown }
        // Confirm the original command is absent under the same live authority.
        guard let request = try? http.request("GET", ["v1", "commands", id], token: token()),
              let status = try? await http.exchange(request), (try? checkStamp(stamp)) != nil,
              (try? checkJournalTarget(record.intent.target)) != nil, status.isAuthoritativeCommandAbsence,
              let scope = binding?.scope, var pending = try? journal(scope) else { return unknown }
        pending.commands.removeAll { $0.admission.command_id.opaqueID == id.opaqueID }
        guard (try? save(pending, scope: scope)) != nil else { return unknown }
        return refusal
    }
}

