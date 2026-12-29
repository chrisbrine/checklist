import Foundation

public struct DraftScope: Hashable, Codable, Sendable {
    public let projectID: String?
    public let form: String

    public init(projectID: String?, form: String) {
        self.projectID = projectID
        self.form = form
    }

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.projectID.opaqueID == rhs.projectID.opaqueID && lhs.form.opaqueID == rhs.form.opaqueID
    }

    public func hash(into hasher: inout Hasher) {
        hasher.combine(projectID.opaqueID)
        hasher.combine(form.opaqueID)
    }
}

public struct OwnerIntent: Codable, Equatable, Sendable {
    private static let ownerEnrollment = "POST /v1/auth/owner/enrollments"
    private static let machineEnrollment = "POST /v1/auth/machines/enrollments"
    private static let keyApproval = "POST /v1/auth/issuers/{id}/key-approvals"
    public let method: String
    public let target: DraftScope
    public let arguments: Data
    public let route: [String]?
    public let pathArgumentNames: [String]
    public let idInBody: Bool
    // Older journal entries omit this field and keep their original signing basis.
    private let projectIDInBody: Bool?

    public struct BodyFields: Sendable {
        let commandID: Bool
        let projectID: Bool
        let pathArguments: [String]

        public init(commandID: Bool = false, projectID: Bool = false, pathArguments: [String] = []) {
            self.commandID = commandID
            self.projectID = projectID
            self.pathArguments = pathArguments
        }
    }

    public init(
        method: String, target: DraftScope, arguments: Data, route: [String]? = nil,
        bodyFields: BodyFields = .init()
    ) {
        self.method = method
        self.target = target
        self.arguments = arguments
        self.route = route
        self.pathArgumentNames = bodyFields.pathArguments
        self.idInBody = bodyFields.commandID
        self.projectIDInBody = bodyFields.projectID ? true : nil
    }

    func parts() throws -> (normalized: Data, wire: Data) {
        let machine = MachineAdministration.Kind.allCases.first { $0.method == method }
        guard isEnrollment || machine != nil || method == MachineRevocation.method || isNamedCommand,
              (1...512).contains(target.form.utf8.count), arguments.count <= 128 * 1024,
        route.map({ $0.first == "v1" }) != false,
        route != nil || pathArgumentNames.isEmpty else { throw ClientError.invalidRequest }
        let canonical = try CanonicalJSON.encode(arguments)
        guard let object = try JSONSerialization.jsonObject(with: canonical) as? [String: Any],
              object["command_id"] == nil,
              object["origin"] == nil, object["actor"] == nil, object["human_origin"] == nil,
              object["device_id"] == nil, object["role"] == nil else { throw ClientError.invalidRequest }
        if isEnrollment { return try enrollmentParts(object) }
        try validateProject(in: object)
        if let machine {
            return (canonical, try MachineAdministration.parts(self, kind: machine, canonical: canonical))
        }
        if method == MachineRevocation.method {
            return try MachineRevocation.parts(self, object: object, canonical: canonical)
        }
        guard route?.starts(with: ["v1", "auth"]) != true else { throw ClientError.invalidRequest }
        // The normalized digest covers path fields. The typed HTTP route consumes them.
        var wireObject = object
        for name in pathArgumentNames {
            guard let value = wireObject.removeValue(forKey: name) as? String,
                  route?.contains(where: { $0.opaqueID == value.opaqueID }) == true else {
                throw ClientError.invalidRequest
            }
        }
        let wire = pathArgumentNames.isEmpty ? canonical : try JSONSerialization.data(withJSONObject: wireObject)
        let normalized = try normalizedArguments(object, canonical: canonical)
        return (normalized, wire)
    }

    private var isNamedCommand: Bool {
        (1...96).contains(method.utf8.count) && method.utf8.allSatisfy { (97...122).contains($0) || (48...57).contains($0) || $0 == 95 }
    }

    private func normalizedArguments(_ fields: [String: Any], canonical: Data) throws -> Data {
        var fields = fields
        if projectIDInBody == true { fields.removeValue(forKey: "project_id") }
        if method == "message_send", let content = fields["content"] as? [String: Any] {
            let serialized = try JSONSerialization.data(withJSONObject: content)
            fields["content"] = String(decoding: try CanonicalJSON.encode(serialized), as: UTF8.self)
        } else if projectIDInBody != true { return canonical }
        return try JSONSerialization.data(withJSONObject: fields)
    }

    private func validateProject(in object: [String: Any]) throws {
        if projectIDInBody == true {
            guard let project = object["project_id"] as? String, let scope = target.projectID,
                  project.opaqueID == scope.opaqueID, !pathArgumentNames.contains("project_id") else {
                throw ClientError.invalidRequest
            }
        } else if let bodyProject = object["project_id"] {
            guard let project = bodyProject as? String, project.opaqueID == target.projectID.opaqueID else {
                throw ClientError.invalidRequest
            }
        }
    }

    var isEnrollment: Bool { [Self.ownerEnrollment, Self.machineEnrollment, Self.keyApproval].contains(method) }

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.method == rhs.method && lhs.target == rhs.target && lhs.arguments == rhs.arguments &&
            lhs.route?.map(\.opaqueID) == rhs.route?.map(\.opaqueID) && lhs.pathArgumentNames == rhs.pathArgumentNames &&
            lhs.idInBody == rhs.idInBody && lhs.projectIDInBody == rhs.projectIDInBody
    }

    private func enrollmentParts(_ object: [String: Any]) throws -> (Data, Data) {
        guard target.projectID == nil, projectIDInBody != true, pathArgumentNames.isEmpty, !idInBody,
              Set(object.keys).isSubset(of: ["purpose", "target", "machine"]),
              let purpose = object["purpose"] as? String, var key = object["target"] as? [String: Any],
              Set(key.keys).isSubset(of: ["issuer_id", "fingerprint", "purpose", "generation"]),
              let issuer = key["issuer_id"] as? String, !issuer.isEmpty,
              (key["fingerprint"] as? String)?.isDigest == true,
              let keyPurpose = key["purpose"] as? String else { throw ClientError.invalidRequest }
        if key["generation"] is NSNull { key["generation"] = nil }
        let machine = object["machine"] ?? NSNull()
        let expected: (path: [String], machine: Bool, rotation: Bool)
        switch (method, purpose, keyPurpose) {
        case (Self.ownerEnrollment, "additional_owner", "owner_signing"):
            expected = (["v1", "auth", "owner", "enrollments"], false, false)
        case (Self.machineEnrollment, "machine_enroll", "machine_attestation"):
            expected = (["v1", "auth", "machines", "enrollments"], true, false)
        case (Self.keyApproval, "owner_key_rotation", "owner_signing"),
             (Self.keyApproval, "owner_key_rotation", "owner_transport"):
            expected = (["v1", "auth", "issuers", issuer, "key-approvals"], false, true)
        case (Self.keyApproval, "machine_key_rotation", "machine_attestation"):
            expected = (["v1", "auth", "issuers", issuer, "key-approvals"], true, true)
        default: throw ClientError.invalidRequest
        }
        guard route?.map(\.opaqueID) == expected.path.map(\.opaqueID),
              expected.rotation ? (key["generation"] as? String)?.isGeneration == true : key["generation"] == nil,
              expected.machine ? machine is [String: Any] : machine is NSNull else { throw ClientError.invalidRequest }
        let body = try JSONSerialization.data(withJSONObject: ["purpose": purpose, "target": key, "machine": machine])
        return (body, body)
    }

    func matches(_ other: Self) throws -> Bool {
        guard method == other.method, target == other.target, route?.map(\.opaqueID) == other.route?.map(\.opaqueID),
              idInBody == other.idInBody, pathArgumentNames == other.pathArgumentNames else { return false }
        let left = try parts()
        let right = try other.parts()
        return try CanonicalJSON.encode(left.normalized) == CanonicalJSON.encode(right.normalized) &&
            CanonicalJSON.encode(left.wire) == CanonicalJSON.encode(right.wire)
    }
}
