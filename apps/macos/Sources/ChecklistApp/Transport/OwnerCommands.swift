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
        guard isEnrollment || ((1...96).contains(method.utf8.count) && method.utf8.allSatisfy({
            (97...122).contains($0) || (48...57).contains($0) || $0 == 95
        })), (1...512).contains(target.form.utf8.count), arguments.count <= 128 * 1024,
        route.map({ $0.first == "v1" }) != false,
        route != nil || pathArgumentNames.isEmpty else { throw ClientError.invalidRequest }
        let canonical = try CanonicalJSON.encode(arguments)
        guard var object = try JSONSerialization.jsonObject(with: canonical) as? [String: Any],
              object["command_id"] == nil,
              object["origin"] == nil, object["actor"] == nil, object["human_origin"] == nil,
              object["device_id"] == nil, object["role"] == nil else { throw ClientError.invalidRequest }
        if isEnrollment { return try enrollmentParts(object) }
        guard route?.starts(with: ["v1", "auth"]) != true else { throw ClientError.invalidRequest }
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
        // The normalized digest covers path fields. The typed HTTP route consumes them.
        var wireObject = object
        for name in pathArgumentNames {
            guard let value = wireObject.removeValue(forKey: name) as? String,
                  route?.contains(where: { $0.opaqueID == value.opaqueID }) == true else {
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

private extension HTTPReply {
    var ownerProofRefusal: ClientError? {
        guard response.statusCode == 403, response.mimeType == "application/json", noStore,
              (try? CanonicalJSON.validate(body)) != nil,
              let envelope = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any],
              envelope["command_id"] == nil, envelope["command_outcome"] == nil,
              let error = envelope["error"] as? [String: Any],
              error["code"] as? String == "OWNER_PROOF_REFUSED" else {
            return nil
        }
        let details = error["details"] as? [String: Any]
        let reason = (details?["reason"] as? String) ?? (error["reason"] as? String) ?? (error["message"] as? String)
        return .ownerProofRefused(reason.flatMap { $0.isEmpty ? nil : $0 })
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
    enum MediaDecisionReceipt: String, Codable {
        case awaitingLookup, committed, succeeded
    }

    struct Command: Codable {
        let admission: Admission
        let intent: OwnerIntent
        var feature: CommandFeature? = nil
        var settled: Bool? = nil
        var decisionReceipt: MediaDecisionReceipt? = nil

        var isLinkedMediaDecision: Bool { feature != nil && intent.method == "media_decide" }
        var hasTerminalReceipt: Bool { settled == true || decisionReceipt == .committed || decisionReceipt == .succeeded }
    }

    struct Draft: Codable {
        let target: DraftScope
        let content: Data
    }

    var commands: [Command] = []
    var drafts: [Draft] = []
}

public struct CommandFeature: Codable, Equatable, Sendable {
    public let scope: DraftScope
    public let content: Data?

    public init(scope: DraftScope, content: Data? = nil) {
        self.scope = scope
        self.content = content
    }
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
        guard journal.commands.filter({ $0.settled != true }).count <= 16,
              journal.drafts.count <= 32, data.count <= 512 * 1024 else {
            throw ClientError.journalFull
        }
        try storage.write(data, to: journalAccount(scope))
    }

    public func saveDraft(_ content: Data, target: DraftScope) throws {
        try checkJournalTarget(target)
        guard let scope = binding?.scope, (1...512).contains(target.form.utf8.count) else {
            throw ClientError.pairingRequired
        }
        var value = try journal(scope)
        value.drafts.removeAll { $0.target == target }
        value.drafts.append(.init(target: target, content: content))
        try save(value, scope: scope)
    }

    public func draft(for target: DraftScope) throws -> Data? {
        try checkJournalTarget(target)
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        return try journal(scope).drafts.first { $0.target == target }?.content
    }

    /// By default, includes linked media decisions waiting for feature acknowledgement.
    public func pendingCommandIDs(awaitingReceiptOnly: Bool = false) throws -> [String] {
        guard let scope = binding?.scope else { return [] }
        return try journal(scope).commands.filter {
            $0.settled != true && (!awaitingReceiptOnly || !$0.hasTerminalReceipt)
        }.map(\.admission.command_id)
    }

    public func featureCommand(for target: DraftScope) throws -> (id: String, content: Data?)? {
        try checkJournalTarget(target)
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        return try journal(scope).commands.first { $0.feature?.scope == target }
            .map { ($0.admission.command_id, $0.feature?.content) }
    }

    public func retireFeature(_ target: DraftScope, commandID: String, removeDraft: Bool = false) throws {
        try retireFeature(target, commandID: commandID, removeDraft: removeDraft) { $0.hasTerminalReceipt }
    }

    private func retireFeature(_ target: DraftScope, commandID: String, removeDraft: Bool,
                               when canRetire: (Journal.Command) -> Bool) throws {
        try checkJournalTarget(target)
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        var value = try journal(scope)
        guard let index = value.commands.firstIndex(where: { $0.feature?.scope == target }),
              value.commands[index].admission.command_id.opaqueID == commandID.opaqueID,
              canRetire(value.commands[index]) else { throw ClientError.stale }
        value.commands.remove(at: index)
        if removeDraft { value.drafts.removeAll { $0.target == target } }
        try save(value, scope: scope)
    }

    private func checkJournalTarget(_ target: DraftScope) throws {
        try ensureOpen()
        guard target.projectID.map({ !deniedProjects.contains($0.opaqueID) }) != false else { throw ClientError.revoked }
    }

    private func checkConflict(_ intent: OwnerIntent, feature: CommandFeature?, in journal: Journal) throws {
        guard let existing = journal.commands.first(where: {
            $0.intent.target == intent.target || (feature != nil && $0.feature?.scope == feature?.scope)
        }) else { return }
        if existing.feature != nil || feature != nil {
            guard try existing.intent.matches(intent), existing.feature == feature else { throw ClientError.stale }
        }
        throw ClientError.outcomeUnknown(existing.admission.command_id)
    }

    /// Confirm the exact form in the caller, then supply fresh target checks on every send.
    public func sendOwnerCommand(
        _ intent: OwnerIntent, feature: CommandFeature? = nil, verifyTarget: @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        guard live, let scope = binding?.scope else { throw ClientError.stale }
        _ = try intent.parts()
        if let feature {
            guard feature.scope.projectID.opaqueID == intent.target.projectID.opaqueID,
                  (1...512).contains(feature.scope.form.utf8.count), !intent.isEnrollment else { throw ClientError.invalidRequest }
        }
        try await verifyTarget()
        try await verifyCurrentAuthority()
        guard live, binding?.scope == scope else { throw ClientError.stale }
        try checkConflict(intent, feature: feature, in: journal(scope))
        let token = try token()
        let reply = try await post(["v1", "command-admissions"], token: token)
        noteRefusal(reply.response.statusCode, project: nil)
        try reply.validate()
        guard reply.noStore, reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(reply.body)
        let admission = try JSONDecoder().decode(Admission.self, from: reply.body)
        try admission.validate()
        try ensureOpen()
        var record = Journal.Command(admission: admission, intent: intent, feature: feature)
        // Reserve space at admission so recording the receipt cannot grow the journal.
        if record.isLinkedMediaDecision { record.decisionReceipt = .awaitingLookup }
        return try await submit(record, scope: scope, firstSend: true, verifyTarget: verifyTarget)
    }

    /// A 404 leaves the original intent pending unless a fresh read has superseded its saved context confirmation.
    public func recoverCommand(_ id: String, retiringSupersededContext target: DraftScope? = nil) async throws -> CommandReceipt? {
        try ensureOpen()
        guard id.isWireUUID, let scope = binding?.scope,
              let command = try journal(scope).commands.first(where: { $0.admission.command_id.opaqueID == id.opaqueID })
        else { throw ClientError.invalidRequest }
        try checkJournalTarget(command.intent.target)
        try await verifyCurrentAuthority()
        let stamp = authorityStamp
        let reply = try await http.exchange(http.request("GET", ["v1", "commands", id], token: token()))
        try checkStamp(stamp)
        try checkJournalTarget(command.intent.target)
        let status = reply.response.statusCode
        noteRefusal(status, project: command.intent.target.projectID)
        if status == 404 {
            if let target {
                try retireFeature(target, commandID: id, removeDraft: false) {
                    !commandFlights.contains(id.opaqueID) && !$0.hasTerminalReceipt && $0.feature?.content != nil &&
                        ["media_context_approve", "media_context_reconcile"].contains($0.intent.method)
                }
            }
            return nil
        }
        if [401, 410].contains(status) { try reply.validate() }
        let receipt: CommandReceipt
        do {
            receipt = try CommandReceipt(reply: reply, id: id, enrollment: command.intent.isEnrollment)
        } catch where status == 403 {
            throw ClientError.outcomeUnknown(id)
        }
        if receipt.terminal { try finish(receipt, scope: scope) }
        return receipt
    }

    /// Retry is an explicit continuation of the exact form, with a new presence challenge
    /// and the saved proof and ID. The caller revalidates the displayed target again.
    public func retryOwnerCommand(
        _ id: String, matching intent: OwnerIntent? = nil, verifyTarget: @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        if let intent {
            guard let scope = binding?.scope,
                  let command = try journal(scope).commands.first(where: { $0.admission.command_id.opaqueID == id.opaqueID }),
                  try command.intent.matches(intent) else { throw ClientError.stale }
        }
        if let receipt = try await recoverCommand(id), receipt.outcome != "unknown" { return receipt }
        guard live, let scope = binding?.scope,
              let command = try journal(scope).commands.first(where: { $0.admission.command_id.opaqueID == id.opaqueID })
        else { throw ClientError.stale }
        guard !command.hasTerminalReceipt, intent != nil || command.feature == nil else { throw ClientError.stale }
        return try await submit(command, scope: scope, firstSend: false, verifyTarget: verifyTarget)
    }

    private func submit(
        _ record: Journal.Command, scope: InstallationScope, firstSend: Bool,
        verifyTarget: @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        guard let service, live, binding?.scope == scope else { throw ClientError.stale }
        let id = record.admission.command_id
        guard commandFlights.insert(id.opaqueID).inserted else { throw ClientError.outcomeUnknown(id) }
        defer { commandFlights.remove(id.opaqueID) }
        let intent = record.intent
        let project = intent.target.projectID
        let stamp = authorityStamp
        let fields = try intent.parts()

        let projectJSON = try project.map { try JSONEncoder().encode($0) } ?? Data("null".utf8)
        var logical = Data("{\"method\":".utf8)
        logical.append(try JSONEncoder().encode(intent.method))
        logical.append(Data(",\"project_id\":".utf8))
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
        let signature: String
        let accessToken: String
        do {
            let signer = try await authorizeOwnerSigning(reason: "Authorize this Checklist action.")
            try checkStamp(stamp)
            try await verifyTarget()
            try checkStamp(stamp)
            guard live, project.map({ !deniedProjects.contains($0.opaqueID) }) != false else { throw ClientError.stale }
            accessToken = try token()
            signature = try encodedSignature(for: proof.data, using: signer)
        }
        let path = intent.route ?? ["v1", "commands", intent.method]
        var request = try http.request("POST", path, token: accessToken)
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

        // Presence and target checks can suspend. Reserve the form and persist the
        // exact admission only when the execution request is ready to send.
        var pending = try journal(scope)
        let existing = pending.commands.first { $0.intent.target == intent.target }
        if firstSend {
            try checkConflict(intent, feature: record.feature, in: pending)
            pending.commands.append(record)
            try save(pending, scope: scope)
        } else {
            guard let existing, existing.admission.command_id.opaqueID == id.opaqueID, !existing.hasTerminalReceipt else {
                throw ClientError.stale
            }
        }

        let reply: HTTPReply
        do {
            reply = try await http.exchange(request)
            try checkStamp(stamp)
        } catch {
            throw ClientError.outcomeUnknown(id)
        }
        if let refusal = reply.ownerProofRefusal {
            // A retry's refusal leaves the earlier send unresolved.
            if firstSend {
                var pending = try journal(scope)
                pending.commands.removeAll { $0.admission.command_id.opaqueID == id.opaqueID }
                try save(pending, scope: scope)
            }
            throw refusal
        }
        defer { noteRefusal(reply.response.statusCode, project: project) }
        let receipt: CommandReceipt
        do {
            receipt = try CommandReceipt(reply: reply, id: id, enrollment: intent.isEnrollment, firstSend: firstSend)
        } catch {
            throw ClientError.outcomeUnknown(id)
        }
        if receipt.outcome == "unknown" { throw ClientError.outcomeUnknown(id) }
        if receipt.terminal { try finish(receipt, scope: scope) }
        return receipt
    }

    private func finish(_ receipt: CommandReceipt, scope: InstallationScope) throws {
        var value = try journal(scope)
        guard let index = value.commands.firstIndex(where: { $0.admission.command_id.opaqueID == receipt.id.opaqueID }),
              !value.commands[index].hasTerminalReceipt else { return }
        if value.commands[index].feature == nil {
            value.commands.remove(at: index)
        } else if value.commands[index].isLinkedMediaDecision,
                  let outcome = Journal.MediaDecisionReceipt(rawValue: receipt.outcome) {
            value.commands[index].decisionReceipt = outcome
        } else {
            value.commands[index].decisionReceipt = nil
            value.commands[index].settled = true
        }
        try save(value, scope: scope)
    }
}

extension ChecklistClient {
    public enum MediaRead: String, Sendable {
        case publicationPreview = "media_publication_preview"
        case originalLease = "media_original_read"
    }

    public func readMedia(_ operation: MediaRead, project: String, body: Data) async throws -> Projection {
        try ensureOpen()
        guard body.count <= 16 * 1024,
              let fields = try JSONSerialization.jsonObject(with: body) as? [String: Any],
              (fields["project_id"] as? String).opaqueID == project.opaqueID else {
            throw ClientError.invalidRequest
        }
        let canonical = try CanonicalJSON.encode(body)
        guard !deniedProjects.contains(project.opaqueID) else { throw ClientError.revoked }
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        let stamp = authorityStamp
        var request = try http.request("POST", ["v1", "commands", operation.rawValue], token: token())
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = canonical
        let key = ProjectionKey(installation: scope,
                                query: QueryIdentity(url: request.url!, projectID: project, generation: canonical.sha256))
        let id = UUID()
        guard reads[key] != nil || reads.count < 64 else { throw ClientError.stale }
        reads[key]?.task.cancel()
        let outgoing = request
        let task = Task { [http] in try await http.exchange(outgoing) }
        reads[key] = ActiveRead(id: id, task: task)
        defer { if reads[key]?.id == id { reads[key] = nil } }
        let reply = try await withTaskCancellationHandler { try await task.value } onCancel: { task.cancel() }
        try checkStamp(stamp)
        guard !deniedProjects.contains(project.opaqueID) else { throw ClientError.revoked }
        guard reads[key]?.id == id else { throw ClientError.stale }
        noteRefusal(reply.response.statusCode, project: project)
        try reply.validate()
        guard reply.noStore, reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(reply.body)
        return Projection(body: reply.body, etag: nil)
    }
}
