import Foundation

public struct DraftScope: Hashable, Codable, Sendable {
    public let projectID: String?
    public let form: String

    public init(projectID: String?, form: String) {
        self.projectID = projectID
        self.form = form
    }
}

public struct OwnerIntent: Codable, Equatable, Sendable {
    public let method: String
    public let target: DraftScope
    public let arguments: Data
    public let route: [String]?
    public let pathArgumentNames: [String]
    public let idInBody: Bool
    // Older journal entries omit this field and keep their original signing basis.
    private let projectIDInBody: Bool?

    public init(
        method: String, target: DraftScope, arguments: Data, route: [String]? = nil,
        pathArgumentNames: [String] = [], idInBody: Bool = false, projectIDInBody: Bool = false
    ) {
        self.method = method
        self.target = target
        self.arguments = arguments
        self.route = route
        self.pathArgumentNames = pathArgumentNames
        self.idInBody = idInBody
        self.projectIDInBody = projectIDInBody ? true : nil
    }

    func parts() throws -> (normalized: Data, wire: Data) {
        guard (1...96).contains(method.utf8.count), method.utf8.allSatisfy({
            (97...122).contains($0) || (48...57).contains($0) || $0 == 95
        }), (1...512).contains(target.form.utf8.count), arguments.count <= 128 * 1024,
        route.map({ $0.first == "v1" }) != false,
        route != nil || pathArgumentNames.isEmpty else { throw ClientError.invalidRequest }
        let canonical = try CanonicalJSON.encode(arguments)
        guard var object = try JSONSerialization.jsonObject(with: canonical) as? [String: Any],
              object["command_id"] == nil,
              object["origin"] == nil, object["actor"] == nil, object["human_origin"] == nil,
              object["device_id"] == nil, object["role"] == nil else { throw ClientError.invalidRequest }
        if projectIDInBody == true {
            guard let project = object["project_id"] as? String, let scope = target.projectID,
                  project.utf8.elementsEqual(scope.utf8), !pathArgumentNames.contains("project_id") else {
                throw ClientError.invalidRequest
            }
        } else if let bodyProject = object["project_id"] {
            guard let project = bodyProject as? String, project == target.projectID else {
                throw ClientError.invalidRequest
            }
        }
        // The normalized digest covers path fields. The typed HTTP route consumes them.
        var wireObject = object
        for name in pathArgumentNames {
            guard let value = wireObject.removeValue(forKey: name) as? String, route?.contains(value) == true else {
                throw ClientError.invalidRequest
            }
        }
        let wire = pathArgumentNames.isEmpty ? canonical : try JSONSerialization.data(withJSONObject: wireObject)
        guard projectIDInBody == true else { return (canonical, wire) }
        // The server uses the body selector as the logical command's top-level scope.
        object.removeValue(forKey: "project_id")
        let normalized = try JSONSerialization.data(withJSONObject: object)
        return (normalized, wire)
    }
}

public struct CommandReceipt: Sendable {
    public let id: String
    public let outcome: String
    public let operationID: String?
    public let body: Data

    public var terminal: Bool { outcome != "accepted" && outcome != "unknown" }

    struct ResultFields: Decodable {
        let command_id: String
        let command_outcome: String
        let operation_id: String?
    }

    init(reply: HTTPReply, id: String) throws {
        try CanonicalJSON.validate(reply.body)
        let result = try JSONDecoder().decode(ResultFields.self, from: reply.body)
        guard result.command_id == id,
              ["accepted", "succeeded", "committed", "rejected", "failed", "unknown"].contains(result.command_outcome),
              result.operation_id.map({ $0.isWireUUID }) != false,
              (result.command_outcome != "accepted" || result.operation_id != nil) else {
            throw ClientError.invalidResponse
        }
        self.id = id
        outcome = result.command_outcome
        operationID = result.operation_id
        body = reply.body
    }
}

private struct Admission: Codable {
    let command_id: String
    let command_admission: String

    func validate() throws {
        guard command_id.isWireUUID, command_id.dropFirst(14).first == "4",
              command_admission.isOpaqueHeader, command_admission.utf8.count <= 512 else {
            throw ClientError.invalidResponse
        }
    }
}

private struct Journal: Codable {
    struct Command: Codable {
        let admission: Admission
        let intent: OwnerIntent
    }

    struct Draft: Codable {
        let target: DraftScope
        let content: Data
    }

    var commands: [Command] = []
    var drafts: [Draft] = []
}

extension ChecklistClient {
    private func journalAccount(_ scope: InstallationScope) -> String {
        let fields = [scope.origin.description, scope.serverID, scope.incarnation, scope.authorityEpoch, scope.issuer, scope.issuerGeneration]
        return "journal:" + Data(fields.joined(separator: "\n").utf8).sha256
    }

    private func journal(_ scope: InstallationScope) throws -> Journal {
        guard let data = try storage.read(journalAccount(scope)) else { return Journal() }
        return try JSONDecoder().decode(Journal.self, from: data)
    }

    private func save(_ journal: Journal, scope: InstallationScope) throws {
        let data = try JSONEncoder().encode(journal)
        guard journal.commands.count <= 16, journal.drafts.count <= 32, data.count <= 512 * 1024 else {
            throw ClientError.journalFull
        }
        try storage.write(data, to: journalAccount(scope))
    }

    public func saveDraft(_ content: Data, target: DraftScope) throws {
        try ensureOpen()
        guard let scope = binding?.scope, (1...512).contains(target.form.utf8.count) else {
            throw ClientError.pairingRequired
        }
        var value = try journal(scope)
        value.drafts.removeAll { $0.target == target }
        value.drafts.append(.init(target: target, content: content))
        try save(value, scope: scope)
    }

    public func draft(for target: DraftScope) throws -> Data? {
        try ensureOpen()
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        return try journal(scope).drafts.first { $0.target == target }?.content
    }

    public func pendingCommandIDs() throws -> [String] {
        guard let scope = binding?.scope else { return [] }
        return try journal(scope).commands.map(\.admission.command_id)
    }

    /// Confirm the exact form in the caller, then supply fresh target checks on every send.
    public func sendOwnerCommand(
        _ intent: OwnerIntent, verifyTarget: @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        guard live, let scope = binding?.scope else { throw ClientError.stale }
        _ = try intent.parts()
        try await verifyTarget()
        try await verifyCurrentAuthority()
        guard live, binding?.scope == scope else { throw ClientError.stale }
        if let existing = try journal(scope).commands.first(where: { $0.intent.target == intent.target }) {
            throw ClientError.outcomeUnknown(existing.admission.command_id)
        }
        let token = try token()
        let reply = try await post(["v1", "command-admissions"], token: token)
        noteRefusal(reply.response.statusCode, project: nil)
        try reply.validate()
        guard reply.noStore, reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(reply.body)
        let admission = try JSONDecoder().decode(Admission.self, from: reply.body)
        try admission.validate()
        try ensureOpen()
        let record = Journal.Command(admission: admission, intent: intent)
        return try await submit(record, scope: scope, firstSend: true, verifyTarget: verifyTarget)
    }

    /// Receipt lookup never issues a write or prompts. A 404 leaves the original intent pending.
    public func recoverCommand(_ id: String) async throws -> CommandReceipt? {
        try ensureOpen()
        guard id.isWireUUID, let scope = binding?.scope,
              let command = try journal(scope).commands.first(where: { $0.admission.command_id == id })
        else { throw ClientError.invalidRequest }
        try await verifyCurrentAuthority()
        let stamp = authorityStamp
        let reply = try await http.exchange(http.request("GET", ["v1", "commands", id], token: token()))
        try checkStamp(stamp)
        noteRefusal(reply.response.statusCode, project: command.intent.target.projectID)
        if reply.response.statusCode == 404 { return nil }
        if [401, 403, 410].contains(reply.response.statusCode) { try reply.validate() }
        let receipt = try CommandReceipt(reply: reply, id: id)
        if receipt.terminal { try finish(id, scope: scope) }
        return receipt
    }

    /// Retry is an explicit continuation of the exact form, with a new presence challenge
    /// and the saved proof and ID. The caller revalidates the displayed target again.
    public func retryOwnerCommand(
        _ id: String, verifyTarget: @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        if let receipt = try await recoverCommand(id), receipt.outcome != "unknown" { return receipt }
        guard live, let scope = binding?.scope,
              let command = try journal(scope).commands.first(where: { $0.admission.command_id == id })
        else { throw ClientError.stale }
        return try await submit(command, scope: scope, firstSend: false, verifyTarget: verifyTarget)
    }

    private func submit(
        _ record: Journal.Command, scope: InstallationScope, firstSend: Bool,
        verifyTarget: @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        guard let service, live, binding?.scope == scope else { throw ClientError.stale }
        let id = record.admission.command_id
        guard commandFlights.insert(id).inserted else { throw ClientError.outcomeUnknown(id) }
        defer { commandFlights.remove(id) }
        let intent = record.intent
        let project = intent.target.projectID
        let stamp = authorityStamp
        let fields = try intent.parts()

        let projectJSON = try project.map { try JSONEncoder().encode($0) } ?? Data("null".utf8)
        var logical = Data("{\"method\":\"\(intent.method)\",\"project_id\":".utf8)
        logical.append(projectJSON)
        logical.append(Data(",\"args\":".utf8))
        logical.append(fields.normalized)
        logical.append(125)
        let digest = try CanonicalJSON.encode(logical).sha256

        var challengeFields = ["method": intent.method, "command_id": id, "payload_sha256": digest]
        challengeFields["project_id"] = project
        let challengeReply = try await post(["v1", "auth", "owner", "challenges"], fields: challengeFields, token: token())
        try checkStamp(stamp)
        noteRefusal(challengeReply.response.statusCode, project: project)
        let challenge = try challengeReply.privateData(SigningChallenge.self)
        let proof = try challenge.message(
            at: origin, service: service, purpose: "owner_command", method: intent.method,
            issuer: scope.issuer, generation: scope.issuerGeneration, project: project, command: id, digest: digest
        )
        let signature = try await signOwner(proof.data, reason: "Authorize this Checklist action.")
        try await verifyTarget()
        try checkStamp(stamp)
        guard live, project.map({ !deniedProjects.contains($0) }) != false else { throw ClientError.stale }
        let path = intent.route ?? ["v1", "commands", intent.method]
        var request = try http.request("POST", path, token: token())
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(id, forHTTPHeaderField: "Checklist-Command-Id")
        request.setValue(record.admission.command_admission, forHTTPHeaderField: "Checklist-Command-Admission")
        request.setValue(scope.issuer, forHTTPHeaderField: "Checklist-Device-Id")
        request.setValue(challenge.challenge_id, forHTTPHeaderField: "Checklist-Challenge-Id")
        request.setValue(signature, forHTTPHeaderField: "Checklist-Signature")
        if intent.idInBody {
            guard var body = try JSONSerialization.jsonObject(with: fields.wire) as? [String: Any] else {
                throw ClientError.invalidRequest
            }
            body["command_id"] = id
            request.httpBody = try JSONSerialization.data(withJSONObject: body)
        } else {
            request.httpBody = fields.wire
        }

        // Signing and target checks can suspend. Reserve the form and persist the
        // exact admission only when the execution request is ready to send.
        var pending = try journal(scope)
        let existing = pending.commands.first { $0.intent.target == intent.target }
        if firstSend {
            if let existing { throw ClientError.outcomeUnknown(existing.admission.command_id) }
            pending.commands.append(record)
            try save(pending, scope: scope)
        } else {
            guard existing?.admission.command_id == id else { throw ClientError.stale }
        }

        let receipt: CommandReceipt
        do {
            let reply = try await http.exchange(request)
            try checkStamp(stamp)
            noteRefusal(reply.response.statusCode, project: project)
            receipt = try CommandReceipt(reply: reply, id: id)
        } catch {
            throw ClientError.outcomeUnknown(id)
        }
        if receipt.outcome == "unknown" { throw ClientError.outcomeUnknown(id) }
        if receipt.terminal { try finish(id, scope: scope) }
        return receipt
    }

    private func finish(_ id: String, scope: InstallationScope) throws {
        var value = try journal(scope)
        value.commands.removeAll { $0.admission.command_id == id }
        try save(value, scope: scope)
    }
}
