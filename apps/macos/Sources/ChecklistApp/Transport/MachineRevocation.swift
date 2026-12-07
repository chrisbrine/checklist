import Foundation

package struct MachineRevocation: Sendable {
    static let method = "POST /v1/auth/issuers/{id}/revoke"
    package let issuer: String

    package init(issuer: String) throws {
        guard issuer.isMachineIdentifier, issuer.opaqueID != "unknown".opaqueID else {
            throw ClientError.invalidRequest
        }
        self.issuer = issuer
    }

    package func intent() throws -> OwnerIntent {
        try .init(method: Self.method, target: .init(projectID: nil, form: "machine-revoke:" + Data(issuer.utf8).sha256),
                  arguments: JSONEncoder().encode(["issuer_id": issuer]), route: path)
    }

    package func requireReceipt(_ data: WatchValue) throws {
        guard data["issuer_id"].string.opaqueID == issuer.opaqueID else { throw ClientError.invalidResponse }
    }

    private var path: [String] { ["v1", "auth", "issuers", issuer, "revoke"] }

    static func parts(_ intent: OwnerIntent, object: [String: Any], canonical: Data) throws -> (Data, Data) {
        guard object.count == 1, let issuer = object["issuer_id"] as? String else { throw ClientError.invalidRequest }
        let expected = try Self(issuer: issuer).intent()
        guard intent.route?.map(\.opaqueID) == expected.route?.map(\.opaqueID),
              intent.target == expected.target, intent.pathArgumentNames.isEmpty, !intent.idInBody else {
            throw ClientError.invalidRequest
        }
        return (canonical, Data("{}".utf8))
    }
}

extension String {
    package var isMachineIdentifier: Bool {
        (1...512).contains(utf8.count) && utf8.allSatisfy {
            (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || [45, 46, 95].contains($0)
        }
    }
}
