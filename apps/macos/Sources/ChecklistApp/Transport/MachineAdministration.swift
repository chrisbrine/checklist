import Foundation

package struct MachineAdministration: Equatable, Sendable {
    package enum Kind: String, CaseIterable, Sendable {
        case associate, rename, grants

        var method: String {
            switch self {
            case .associate: "POST /v1/auth/issuers/{issuer_id}/host"
            case .rename: "POST /v1/auth/computers/{computer_id}/rename"
            case .grants: "POST /v1/auth/issuers/{issuer_id}/grants"
            }
        }

        var identityKey: String { self == .rename ? "computer_id" : "issuer_id" }
        var pathEntity: String { self == .rename ? "computers" : "issuers" }
        var operation: String { self == .associate ? "host" : rawValue }
    }

    package let kind: Kind
    package let identity: String
    let body: [String: WatchValue]
    package var arguments: [String: WatchValue] { body.merging([kind.identityKey: .string(identity)]) { _, new in new } }

    package static func associate(issuer: String, host: MachineHost) throws -> Self {
        try .init(kind: .associate, identity: issuer, body: ["host": .object(host.fields)])
    }

    package static func rename(computer: String, name: String) throws -> Self {
        guard MachineHost.validName(name) else { throw ClientError.invalidRequest }
        return try .init(kind: .rename, identity: computer, body: ["name": .string(name)])
    }

    package static func grants(issuer: String, capabilities: [String], allProjects: Bool? = nil) throws -> Self {
        guard AgentCapabilities.accepts(capabilities) else { throw ClientError.invalidRequest }
        var body: [String: WatchValue] = ["capabilities": .array(capabilities.sorted().map(WatchValue.string))]
        if let allProjects { body["all_projects"] = .boolean(allProjects) }
        return try .init(kind: .grants, identity: issuer, body: body)
    }

    private init(kind: Kind, identity: String, body: [String: WatchValue]) throws {
        if kind == .rename {
            guard MachineHost.validComputer(identity) else { throw ClientError.invalidRequest }
        } else { _ = try MachineRevocation(issuer: identity) }
        self.kind = kind
        self.identity = identity
        self.body = body
    }

    package func intent() throws -> OwnerIntent {
        let form = "machine-\(kind.rawValue):" + Data(identity.utf8).sha256
        return try .init(method: kind.method, target: .init(projectID: nil, form: form),
                         arguments: JSONEncoder().encode(arguments), route: ["v1", "auth", kind.pathEntity, identity, kind.operation])
    }

    static func parts(_ intent: OwnerIntent, kind: Kind, canonical: Data) throws -> Data {
        let fields = try JSONDecoder().decode(WatchValue.self, from: canonical)
        let id = try fields.requiredText(kind.identityKey)
        let command = try decoded(kind, identity: id, fields: fields)
        let expected = try command.intent()
        guard fields == .object(command.arguments), intent.route?.map(\.opaqueID) == expected.route?.map(\.opaqueID),
              intent.target == expected.target, intent.pathArgumentNames.isEmpty, !intent.idInBody else {
            throw ClientError.invalidRequest
        }
        return try JSONEncoder().encode(command.body)
    }

    private static func decoded(_ kind: Kind, identity: String, fields: WatchValue) throws -> Self {
        switch kind {
        case .associate: try associate(issuer: identity, host: .init(wire: fields["host"]))
        case .rename: try rename(computer: identity, name: fields.requiredText("name"))
        case .grants: try grants(issuer: identity, capabilities: fields.requireArray("capabilities").map {
            guard let name = $0.string else { throw ClientError.invalidRequest }
            return name
        }, allProjects: fields["all_projects"].bool)
        }
    }

    package func requireReceipt(_ data: WatchValue) throws {
        guard data["changed"].bool != nil else { throw ClientError.invalidResponse }
        switch kind {
        case .associate, .rename: try requireHostReceipt(data)
        case .grants:
            guard data["issuer_id"].string.opaqueID == identity.opaqueID, data["capabilities"] == body["capabilities"],
                  body["all_projects"].map({ data["all_projects"] == $0 }) ?? true,
                  ["project_count", "workspace_count", "session_count"].allSatisfy({ (data[$0].integer ?? -1) >= 0 }) else {
                throw ClientError.invalidResponse
            }
        }
    }

    private func requireHostReceipt(_ data: WatchValue) throws {
        guard let host = try? MachineHost(wire: data["host"]) else { throw ClientError.invalidResponse }
        if kind == .rename {
            guard host.computer.opaqueID == identity.opaqueID, WatchValue.string(host.name) == body["name"],
                  data["previous_name"].string != nil else { throw ClientError.invalidResponse }
        } else {
            let previous = data["previous_computer_id"]
            guard data["issuer_id"].string.opaqueID == identity.opaqueID, .object(host.fields) == body["host"],
                  previous == .null || previous.string.map(MachineHost.validComputer) == true else {
                throw ClientError.invalidResponse
            }
        }
    }
}
